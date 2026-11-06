// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles (`specs/Session-Handles.md`; migration
//! `20261106000100_session_handles`).
//!
//! A session's handle is its name in a scope, `<qualifier>:<name>`, unique
//! among the live sessions of that scope (SH-AREQ5). Each `session_handles`
//! row binds one name to one session. A binding is **current** until it is
//! released: when another session takes the name over with `--replace`, when
//! a new session claims the name of one that has ended, or when the session
//! is renamed. Released rows stay, so the rows are also the handle's history.
//!
//! A name is claimed when the session's row is first written
//! ([`crate::SessionStore::insert_on`] calls [`SessionHandles::claim_on`] in
//! the same transaction), from what the session's `runtime_config` asks for
//! ([`HandleRequest::from_runtime_config`]). A session that asks for no name is
//! given a generated one (SH-AREQ3). A child session (`<parent>.<suffix>`) has
//! no handle of its own (SH-AREQ1).
//!
//! "Live" is decided when a name is claimed, not when a session ends: a
//! holder whose `sessions.status` is terminal no longer holds the name, and
//! the claim releases it then (`holder_ended`). So no status transition
//! anywhere has to remember to release a name.
//!
//! In this version only SQLite stores claim handles. The hosted plane's
//! posture for this table (Hosted-Tenant-Isolation.md) is milestone M7.

use ah_domain_types::session_handle::{
    HandleScopeKind, SessionHandle, SessionName, generated_name, split_child_session_id,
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
    /// device name. A stored name that is not a valid name (a hand-edited
    /// row) is ignored rather than failing the insert, and a generated name
    /// is used.
    pub fn from_runtime_config(runtime_config: Option<&str>) -> Self {
        let config: serde_json::Value = runtime_config
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(serde_json::Value::Null);
        let host = config
            .get("workspace")
            .and_then(|workspace| workspace.get("host"))
            .and_then(serde_json::Value::as_str)
            .map(ah_domain_types::session_handle::qualifier_from_device_name)
            .unwrap_or_else(ah_domain_types::session_handle::this_host_qualifier);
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
            qualifier: host,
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
    fn as_str(self) -> &'static str {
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
}

impl HandleBinding {
    /// Whether the binding is current.
    pub fn is_current(&self) -> bool {
        self.released.is_none()
    }
}

/// The `session_handles` table. Every function runs on a caller-owned
/// connection, normally the session org's transaction.
pub struct SessionHandles;

const COLUMNS: &str =
    "session_id, scope_kind, qualifier, name, origin, bound_at, released_at, release_reason";

impl SessionHandles {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<HandleBinding> {
        let scope: String = row.try_get("scope_kind")?;
        let name: String = row.try_get("name")?;
        let origin: String = row.try_get("origin")?;
        let released_at: Option<String> = row.try_get("released_at")?;
        let reason: Option<String> = row.try_get("release_reason")?;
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
        })
    }

    /// The current binding of `session_id`, or `None` when it holds no name
    /// (a child session, or a session written before handles existed).
    pub async fn current_for(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM session_handles \
                 WHERE org_id = ? AND session_id = ? AND released_at IS NULL"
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
                "SELECT {COLUMNS} FROM session_handles \
                 WHERE org_id = ? AND session_id = ? ORDER BY id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(session_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The sessions a full handle names: its current holder, else the
    /// session that held it last (superseded), else none (SH-AREQ7).
    pub async fn resolve_full(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        qualifier: &str,
        name: &SessionName,
    ) -> crate::Result<Option<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM session_handles \
                 WHERE org_id = ? AND qualifier = ? AND name = ? \
                 ORDER BY (released_at IS NULL) DESC, id DESC LIMIT 1"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(qualifier)
            .bind(name.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The sessions a short handle names, one per qualifier: each scope's
    /// current holder, else the session that held the name there last. More
    /// than one entry is an ambiguous reference, which the caller reports
    /// with every candidate (SH-AREQ7).
    pub async fn resolve_short(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &SessionName,
    ) -> crate::Result<Vec<HandleBinding>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM session_handles \
                 WHERE org_id = ? AND name = ? \
                 ORDER BY scope_kind, qualifier, (released_at IS NULL) DESC, id DESC"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(name.as_str()).fetch_all(&mut *conn).await?;
        let mut out: Vec<HandleBinding> = Vec::new();
        for row in &rows {
            let binding = Self::map(row)?;
            // The rows are ordered so the first of each scope is the one
            // that counts.
            let seen = out.iter().any(|kept| {
                kept.handle.scope == binding.handle.scope
                    && kept.handle.qualifier == binding.handle.qualifier
            });
            if !seen {
                out.push(binding);
            }
        }
        Ok(out)
    }

    /// Give `session_id` its handle, as its row is first written. Returns
    /// the session's current binding: the one it already has when its row is
    /// written again (a detached launch registers twice), else a new one.
    /// A child session gets `None`.
    ///
    /// Fails with [`crate::Error::SessionNameHeld`], writing nothing, when the
    /// requested name is held by a live session, `replace` is not set and the
    /// request's policy is [`NameConflict::Refuse`].
    pub async fn claim_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        request: &HandleRequest,
        entropy: &mut (dyn FnMut() -> u64 + Send),
    ) -> crate::Result<Option<HandleBinding>> {
        if split_child_session_id(session_id).is_some() {
            return Ok(None);
        }
        if let Some(current) = Self::current_for(conn, org_id, session_id).await? {
            return Ok(Some(current));
        }
        if let Some(name) = &request.name {
            match Self::take(conn, org_id, session_id, request, name, request.replace).await? {
                Taken::Bound(binding) => return Ok(Some(binding)),
                Taken::HeldBy(holder) => {
                    if request.on_conflict == NameConflict::Refuse {
                        return Err(crate::Error::SessionNameHeld {
                            name: name.to_string(),
                            holder_session_id: holder,
                        });
                    }
                }
            }
        }
        for _ in 0..GENERATED_NAME_ATTEMPTS {
            let name = generated_name(entropy());
            let mut generated = request.clone();
            generated.name = None;
            if let Taken::Bound(binding) =
                Self::take(conn, org_id, session_id, &generated, &name, false).await?
            {
                return Ok(Some(binding));
            }
        }
        Err(crate::Error::generic(format!(
            "no free generated session name after {GENERATED_NAME_ATTEMPTS} attempts"
        )))
    }

    /// Change a live session's name (SH-AREQ8). Its current binding is
    /// released as `renamed` and the new name is bound under the same scope,
    /// refusing a name another live session holds unless `replace`.
    pub async fn rename_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        new_name: &SessionName,
        replace: bool,
    ) -> crate::Result<HandleBinding> {
        let current = Self::current_for(conn, org_id, session_id)
            .await?
            .ok_or_else(|| crate::Error::Conflict("the session has no handle".to_string()))?;
        if current.handle.name == *new_name {
            return Ok(current);
        }
        let request = HandleRequest {
            scope: current.handle.scope,
            qualifier: current.handle.qualifier.clone(),
            name: Some(new_name.clone()),
            replace,
            on_conflict: NameConflict::Refuse,
        };
        // Refuse a held name before anything is written, so a refused rename
        // leaves the session with its old name even on a connection that is
        // not in a transaction.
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

    /// Bind `name` to `session_id` in the request's scope unless a live
    /// session holds it. A holder that has ended is released as
    /// `holder_ended`; a live one as `replaced` when `replace` is set.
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
                "SELECT h.session_id AS session_id, \
                        CASE WHEN s.status IN ({terminal}) THEN 1 ELSE 0 END AS ended \
                   FROM session_handles h JOIN sessions s ON s.id = h.session_id \
                  WHERE h.org_id = ? AND h.scope_kind = ? AND h.qualifier = ? AND h.name = ? \
                    AND h.released_at IS NULL",
                terminal = crate::task_operations::TERMINAL_SESSION_STATUSES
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
            let ended: i64 = holder.try_get("ended")?;
            if holder_id != session_id {
                let reason = if ended != 0 {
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
        sqlx::query(&insert)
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
            .await?;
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

enum Taken {
    Bound(HandleBinding),
    HeldBy(String),
}

/// Random bits for [`generated_name`], from a fresh v4 UUID (the operating
/// system's generator), so claims need no generator state of their own.
pub fn random_entropy() -> u64 {
    uuid::Uuid::new_v4().as_u64_pair().0
}

impl SessionHandles {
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
                    AND h.released_at IS NULL AND h.session_id <> ? \
                    AND s.status NOT IN ({terminal})",
                terminal = crate::task_operations::TERMINAL_SESSION_STATUSES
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
}
