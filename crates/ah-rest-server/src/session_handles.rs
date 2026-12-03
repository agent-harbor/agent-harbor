// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles on this server (`specs/Session-Handles.md`).
//!
//! The handles themselves are claimed by the session store when a session's
//! row is written (`ah_local_db::session_handles`). This module is what the
//! REST surface does with them:
//!
//! * **Showing them** (SH-AREQ6): [`handle_views`] reads the current handle
//!   of many sessions in one query, so a list costs one lookup, not one per
//!   row. A child session (`<parent>.<suffix>`, its parent a session of the
//!   store) has no handle of its own and is shown as its parent's followed
//!   by `.<suffix>` (SH-AREQ1).
//! * **Resolving references** (SH-AREQ7): [`resolve_reference`] reads a
//!   reference typed or quoted by a person — an exact id, a full handle
//!   `<qualifier>:<name>`, a short handle `@<name>`, or an id prefix, in that
//!   order — into one session, or every candidate when it names more than
//!   one. `GET /api/v1/sessions/resolve` answers with it, and
//!   [`resolve_session_path_reference`] applies it to the `{id}` of every
//!   `/api/v1/sessions/{id}/…` route before the router sees the request.
//!
//! * **Responsibilities** (SH-AREQ9, SH-AREQ10): `responsibility:<label>`
//!   is step 2 of the order, read through the operator's binding of the
//!   label to a handle ([`ah_local_db::session_responsibilities`]) to the
//!   session holding that handle now, and checked against the other
//!   sources of a label ([`ResponsibilityContext`]). Unlike a handle, it
//!   never resolves to an ended session: a bound handle with no live holder
//!   is refused `410`, naming the last holder ([`responsibility_refusal_response`]).
//!   [`responsibilities_of`] answers the labels a session holds.
//!
//! Only SQLite stores claim handles in this version (milestone M7 serves them
//! on the hosted plane), so on PostgreSQL no handle is read, no
//! responsibility is bound, and only exact ids and id prefixes resolve.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ah_domain_types::session_handle::{
    HandleScopeKind, ResponsibilityLabel, SessionHandle, SessionName, SessionRef,
    split_child_session_id,
};
use ah_local_db::session_handles::{HandleBinding, SessionHandles};
use ah_local_db::session_responsibilities::{
    HandleHolder, ResponsibilityBinding, SessionResponsibilities,
};
use ah_local_db::{Database, DatabaseBackend, TenantContext};
use ah_rest_api_contract::{
    AMBIGUOUS_RESPONSIBILITY_CODE, AmbiguousSessionReference, RESPONSIBILITY_NAMES_A_PERSON_CODE,
    RESPONSIBILITY_NOT_BOUND_CODE, RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE,
    ResponsibilityCandidate, ResponsibilityLastHolder, ResponsibilityRefusal,
    SESSION_ID_PREFIX_MIN_LEN, SessionHandleHistoryEntry, SessionHandleView,
    SessionReferenceCandidate,
};
use axum::{
    extract::{Request, State},
    http::{StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sqlx::Row;

use crate::config::DeploymentMode;
use crate::cross_agent_directory::{DirectorySources, LiveDirectorySources};
use crate::state::AppState;

/// How many ids one `IN (…)` list binds: well under SQLite's default limit
/// of 32,766 bound variables, and small enough for PostgreSQL's planner.
const IN_LIST_CHUNK: usize = 500;

/// How many ids of one kind, top-level or child, an id prefix is matched
/// against at most. The two kinds are read separately, so children never
/// crowd out a top-level match, and the SQL matches each id as
/// [`head_prefixes`] does: a prefix matching more ids of the kind it
/// resolves to is ambiguous whichever of them are read, and the `409` lists
/// at most this many.
const PREFIX_CANDIDATE_LIMIT: usize = 64;

/// Whether this database's store claims handles (SQLite only, until M7),
/// and so keeps responsibility bindings.
pub fn serves_handles(db: &Database) -> bool {
    matches!(db.backend(), DatabaseBackend::Sqlite)
}

/// The handle each of `session_ids` is shown with, keyed by id, with whether
/// it is superseded: the one it holds, else the one it held last (a session
/// whose handle moved on keeps it in its record marked superseded,
/// SH-AREQ5). A session that never held one is absent.
async fn shown_handles(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_ids: &BTreeSet<&str>,
) -> ah_local_db::Result<HashMap<String, (SessionHandle, bool)>> {
    let mut out: HashMap<String, (SessionHandle, bool)> = HashMap::new();
    let ids: Vec<&str> = session_ids.iter().copied().collect();
    for chunk in ids.chunks(IN_LIST_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        // Oldest first, so a later row (and the current one, which is always
        // the session's latest) replaces an earlier one.
        let sql = ah_local_db::dialect::portable_conn(
            conn,
            &format!(
                "SELECT session_id, scope_kind, qualifier, name, \
                        CASE WHEN released_at IS NULL THEN 0 ELSE 1 END AS released \
                   FROM session_handles \
                  WHERE org_id = ? AND session_id IN ({placeholders}) \
                  ORDER BY id"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(*id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            let session_id: String = row.try_get("session_id")?;
            let scope: String = row.try_get("scope_kind")?;
            let name: String = row.try_get("name")?;
            let released: i64 = row.try_get("released")?;
            // The store wrote only valid rows; one that no longer reads (a
            // hand-edited database) is shown as no handle, not as an error
            // that would fail the whole list.
            let (Some(scope), Ok(name)) =
                (HandleScopeKind::parse(&scope), SessionName::parse(&name))
            else {
                tracing::warn!(
                    session_id = %session_id,
                    "a stored session handle does not read back; the session is shown without it"
                );
                continue;
            };
            let handle = SessionHandle {
                scope,
                qualifier: row.try_get("qualifier")?,
                name,
            };
            out.insert(session_id, (handle, released != 0));
        }
    }
    Ok(out)
}

/// The handle every one of `session_ids` is shown with, keyed by id: its
/// own ([`shown_handles`]), or, for a dotted id with none, its parent's
/// followed by `.<suffix>`. A session with neither is absent from the map.
///
/// A dotted id is a child only when its parent is a session of the store
/// (`ah_local_db::session_handles`): a dotted id with no such parent (an
/// imported `foo.bar`) holds a handle of its own, and so may one whose
/// parent was written after it. So the session's own binding wins, and the
/// parent's is used only when it has none; a parent with a binding exists,
/// since a binding's session row does.
async fn handle_views_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_ids: &[&str],
) -> ah_local_db::Result<HashMap<String, SessionHandleView>> {
    let mut owners: BTreeSet<&str> = session_ids.iter().copied().collect();
    owners.extend(
        session_ids
            .iter()
            .filter_map(|id| split_child_session_id(id).map(|(parent, _)| parent)),
    );
    let handles = shown_handles(conn, org_id, &owners).await?;
    Ok(session_ids
        .iter()
        .filter_map(|id| {
            let view = if let Some((handle, superseded)) = handles.get(*id) {
                SessionHandleView::of(handle).superseded(*superseded)
            } else {
                let (parent, suffix) = split_child_session_id(id)?;
                let (handle, superseded) = handles.get(parent)?;
                SessionHandleView::of_child(handle, suffix).superseded(*superseded)
            };
            Some(((*id).to_string(), view))
        })
        .collect())
}

/// The handle each of `session_ids` is shown with in `tenant`
/// ([`handle_views_on`]), in one tenant transaction. Empty on a store that
/// claims no handles.
pub async fn handle_views(
    db: &Database,
    tenant: &TenantContext,
    session_ids: &[&str],
) -> ah_local_db::Result<HashMap<String, SessionHandleView>> {
    if session_ids.is_empty() || !serves_handles(db) {
        return Ok(HashMap::new());
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let views = handle_views_on(tx.as_mut(), org_id, session_ids).await?;
    tx.commit().await?;
    Ok(views)
}

/// Every name `session_id` has held in `tenant`, oldest first, as
/// `GET /api/v1/sessions/{id}` lists it (SH-AREQ5, SH-AREQ8). Empty for a
/// session that never held a name of its own (a child session, one written
/// before handles) and on a store that claims no handles.
pub async fn handle_history_of(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
) -> ah_local_db::Result<Vec<SessionHandleHistoryEntry>> {
    if !serves_handles(db) {
        return Ok(Vec::new());
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let history = SessionHandles::history(tx.as_mut(), org_id, session_id).await?;
    tx.commit().await?;
    Ok(history.iter().map(history_entry).collect())
}

/// One binding as the handle history shows it. A released binding, or one
/// whose holder has ended, is marked superseded, as [`handle_views`] marks
/// the handle a session no longer holds.
fn history_entry(binding: &HandleBinding) -> SessionHandleHistoryEntry {
    let (released_at, release_reason) = match &binding.released {
        Some((at, reason)) => (Some(at.clone()), Some(reason.as_str().to_string())),
        None => (None, None),
    };
    SessionHandleHistoryEntry {
        handle: SessionHandleView::of(&binding.handle).superseded(binding.released.is_some()),
        requested: binding.requested,
        bound_at: binding.bound_at.clone(),
        released_at,
        release_reason,
    }
}

/// Rename `session_id` in `tenant` to `name` (SH-AREQ8), in one tenant
/// transaction: the name is taken in the scope of the session's last
/// binding, the old one is kept in its history released as `renamed`.
///
/// Refusals are the store's, and the caller answers them as conflicts: a
/// live session of the scope holding `name`
/// ([`ah_local_db::Error::SessionNameHeld`], naming it), a session that has
/// ended or never held a name ([`ah_local_db::Error::Conflict`]). A store
/// that claims no handles refuses every rename the same way, since it has no
/// name to change. Renaming a session to the name it holds changes nothing.
pub async fn rename(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
    name: &SessionName,
) -> ah_local_db::Result<HandleBinding> {
    if !serves_handles(db) {
        return Err(ah_local_db::Error::Conflict(
            "this server keeps no session names (Session-Handles.md M7)".to_string(),
        ));
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let binding = SessionHandles::rename_on(tx.as_mut(), org_id, session_id, name, false).await?;
    tx.commit().await?;
    Ok(binding)
}

/// Apply the name a re-registration carries to a session another machine's
/// daemon registered (SH-AREQ8: the session was renamed on its machine, and
/// the hub follows), on `conn`, the registration's tenant transaction.
///
/// Only a session that holds a name here is renamed, and only to a name
/// free in that name's scope: a superseded session never takes a name back
/// (SH-AREQ5), and a name another live session holds here is not taken over,
/// as a first registration's is not. In both cases the session keeps the
/// name it has, and the registration's answer carries that one. Returns the
/// session's new binding when the name changed, `None` when it did not.
pub async fn follow_registered_name(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
    name: &SessionName,
) -> ah_local_db::Result<Option<HandleBinding>> {
    let Some(current) = SessionHandles::current_for(conn, org_id, session_id).await? else {
        return Ok(None);
    };
    if current.handle.name == *name || !current.holder_live {
        return Ok(None);
    }
    // Under a savepoint: a refusal the store reaches after releasing the old
    // name (a claim racing in) is rolled back to it, so the registration's
    // transaction, which commits either way, never leaves the session
    // without a name.
    let mut savepoint = sqlx::Connection::begin(&mut *conn).await?;
    match SessionHandles::rename_on(savepoint.as_mut(), org_id, session_id, name, false).await {
        Ok(binding) => {
            savepoint.commit().await?;
            Ok(Some(binding))
        }
        Err(ah_local_db::Error::SessionNameHeld { .. } | ah_local_db::Error::Conflict(_)) => {
            savepoint.rollback().await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Announce a rename on the lifecycle feed (SH-AREQ8, WSID-AREQ1): a
/// follower's session list, the WebUI sidebar among them, reads the sessions
/// once and then follows the feed (OBS-M16), so without a frame a renamed
/// session would keep its old name there until the next resync. Call it after
/// the rename's transaction committed. A server without a lifecycle journal,
/// or a session the journal has not published as active, announces nothing.
pub fn announce_rename(state: &AppState, session_id: &str, binding: &HandleBinding) {
    if let Some(journal) = state.session_store.session_lifecycle() {
        journal.handle_changed(session_id, SessionHandleView::of(&binding.handle));
    }
}

/// What a session reference names (SH-AREQ7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionResolution {
    /// One session. `superseded` when the reference was a handle that no
    /// longer names a live session through this one: it was released (moved
    /// to another session, or claimed after this one ended) or this session
    /// has ended, and this is the session that held it last
    /// ([`HandleBinding::is_superseded`]).
    Found {
        session_id: String,
        superseded: bool,
    },
    /// More than one session, each with its handle.
    Ambiguous(Vec<SessionReferenceCandidate>),
    /// Nothing in this tenant's store.
    NotFound,
    /// A `responsibility:<label>` reference that names no one session
    /// (SH-AREQ9): its label is bound to nothing (`404`), found in several
    /// sources (`409`), bound to a handle no live session holds (`410`), or
    /// names only a person (`422`). Answered with
    /// [`responsibility_refusal_response`].
    ResponsibilityRefused(Box<ResponsibilityRefusal>),
}

/// The sources a `responsibility:<label>` reference is looked up in besides
/// the operator's binding (`specs/Cross-Agent-Messaging.md` § The Recipient
/// Directory and Addressing): a Delegated Agent's purpose or a
/// Scheduled-Task's owner role ([`DirectorySources::standing_agents`]) and
/// `org.toml` people ([`DirectorySources::org_members`]). A newtype so that
/// a test can put its own in [`crate::ServerConfig`], which is `Debug`.
#[derive(Clone)]
pub struct ResponsibilitySources(pub Arc<dyn DirectorySources>);

impl std::fmt::Debug for ResponsibilitySources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResponsibilitySources(..)")
    }
}

/// What a `responsibility:<label>` reference is read against besides the
/// bindings the store keeps (SH-AREQ9).
#[derive(Clone, Default)]
pub struct ResponsibilityContext {
    /// The bindings declared in configuration
    /// (`[session-directory.responsibilities]`), label to full handle,
    /// already validated ([`crate::config::responsibility_bindings_from_toml`]).
    pub configured: BTreeMap<String, String>,
    /// The label's other sources; `None` consults none.
    pub sources: Option<ResponsibilitySources>,
}

impl ResponsibilityContext {
    /// The context a server resolves `tenant`'s references in: its
    /// configured bindings (which bind in the default tenant, a single-user
    /// hub's only one) and the live directory sources.
    pub fn of(state: &AppState, tenant: &TenantContext) -> Self {
        let org_id = tenant.org_id().as_str();
        let configured = if org_id == TenantContext::default().org_id().as_str() {
            state.config.responsibility_bindings.clone()
        } else {
            BTreeMap::new()
        };
        #[cfg(feature = "test-support")]
        if let Some(sources) = &state.config.responsibility_sources {
            return Self {
                configured,
                sources: Some(sources.clone()),
            };
        }
        let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
        let live = LiveDirectorySources::new(
            state.session_store.clone(),
            state.db.clone(),
            org_id,
            allow_unscoped,
            None,
        );
        Self {
            configured,
            sources: Some(ResponsibilitySources(Arc::new(live))),
        }
    }

    /// The binding `label` has in configuration.
    fn configured_binding(&self, label: &ResponsibilityLabel) -> Option<ResponsibilityBinding> {
        let handle = self.configured.get(label.as_str())?;
        match SessionRef::parse(handle) {
            SessionRef::Full { qualifier, name } => {
                Some(ResponsibilityBinding::new(label.clone(), &qualifier, name))
            }
            _ => None,
        }
    }

    /// Every binding of `org_id`: those declared in configuration, which
    /// win, then those the store keeps, by label. Each with whether it was
    /// configured.
    pub async fn bindings_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> ah_local_db::Result<Vec<(ResponsibilityBinding, bool)>> {
        let mut out: BTreeMap<String, (ResponsibilityBinding, bool)> = BTreeMap::new();
        for binding in SessionResponsibilities::list_on(conn, org_id).await? {
            out.insert(binding.label.as_str().to_string(), (binding, false));
        }
        for label in self.configured.keys() {
            if let Some(binding) = ResponsibilityLabel::parse(label)
                .ok()
                .and_then(|label| self.configured_binding(&label))
            {
                out.insert(label.clone(), (binding, true));
            }
        }
        Ok(out.into_values().collect())
    }

    /// The binding of `label` in `org_id`: the configured one, else the
    /// store's.
    async fn binding_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        label: &ResponsibilityLabel,
    ) -> ah_local_db::Result<Option<ResponsibilityBinding>> {
        if let Some(binding) = self.configured_binding(label) {
            return Ok(Some(binding));
        }
        SessionResponsibilities::get_on(conn, org_id, label).await
    }
}

/// What [`resolve_on`] read: a resolution, or a responsibility whose
/// binding (and its holder) the store answered, still to be checked against
/// the label's other sources outside the transaction.
enum StoreResolution {
    Done(SessionResolution),
    Responsibility {
        label: ResponsibilityLabel,
        bound: Box<Option<(ResponsibilityBinding, HandleHolder)>>,
    },
}

/// Resolve `reference` among `tenant`'s sessions, in the order of
/// SH-AREQ7: an exact session id; a responsibility `responsibility:<label>`
/// (read against the store's bindings only; [`resolve_reference_with`]
/// adds the configured ones and the label's other sources); a full handle `<qualifier>:<name>`; a
/// short handle `@<name>` (or a bare name holding an `@`), matched in every
/// scope; then an id prefix of at least [`SESSION_ID_PREFIX_MIN_LEN`]
/// characters (`specs/CLI/session.md` § Session id prefixes).
///
/// A handle whose name ends in `.<suffix>` with no session holding it whole
/// names the child `<holder>.<suffix>` of the session holding the rest
/// (SH-AREQ1: `host:review-2.corner-cases`).
///
/// Reads the database only: a session the server holds in memory but has not
/// written yet is [`SessionResolution::NotFound`] here, which callers treat
/// as "use the reference as given".
pub async fn resolve_reference(
    db: &Database,
    tenant: &TenantContext,
    reference: &str,
) -> ah_local_db::Result<SessionResolution> {
    resolve_reference_with(db, tenant, reference, &ResponsibilityContext::default()).await
}

/// [`resolve_reference`], with a `responsibility:<label>` reference read
/// against `context`'s configured bindings and other sources too
/// (SH-AREQ9). The store is read in one tenant transaction; the other
/// sources, which open their own, after it ends.
pub async fn resolve_reference_with(
    db: &Database,
    tenant: &TenantContext,
    reference: &str,
    context: &ResponsibilityContext,
) -> ah_local_db::Result<SessionResolution> {
    if reference.is_empty() {
        return Ok(SessionResolution::NotFound);
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let conn = tx.as_mut();
    let read = resolve_on(conn, org_id, reference, serves_handles(db), context).await?;
    tx.commit().await?;
    Ok(match read {
        StoreResolution::Done(resolution) => resolution,
        StoreResolution::Responsibility { label, bound } => {
            let others = match &context.sources {
                Some(sources) => label_in_other_sources(sources.0.as_ref(), &label).await,
                None => Vec::new(),
            };
            decide_responsibility(&label, *bound, others)
        }
    })
}

async fn resolve_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    reference: &str,
    handles: bool,
    context: &ResponsibilityContext,
) -> ah_local_db::Result<StoreResolution> {
    // 1. An id that exists as given is never rewritten.
    if !existing_ids(conn, org_id, &[reference]).await?.is_empty() {
        return Ok(StoreResolution::Done(SessionResolution::Found {
            session_id: reference.to_string(),
            superseded: false,
        }));
    }
    let parsed = SessionRef::parse(reference);
    // 2. A responsibility, through its binding to the handle's holder now.
    // Its prefix is reserved, so it is never read as a full handle below.
    if let SessionRef::Responsibility { label } = parsed {
        if !handles {
            return Ok(StoreResolution::Done(
                SessionResolution::ResponsibilityRefused(Box::new(refusal(
                    RESPONSIBILITY_NOT_BOUND_CODE,
                    &label,
                    format!(
                        "responsibility `{label}` is bound to nothing: this server's store \
                         keeps no responsibility bindings (only single-user hubs do, until \
                         Session-Handles milestone M7)"
                    ),
                ))),
            ));
        }
        let bound = match context.binding_on(conn, org_id, &label).await? {
            Some(binding) => {
                let holder = SessionResponsibilities::holder_on(conn, org_id, &binding).await?;
                Some((binding, holder))
            }
            None => None,
        };
        return Ok(StoreResolution::Responsibility {
            label,
            bound: Box::new(bound),
        });
    }
    if handles {
        let named = match parsed {
            // 3. A full handle.
            SessionRef::Full { qualifier, name } => {
                resolve_full(conn, org_id, &qualifier, &name).await?
            }
            // 4. A short handle.
            SessionRef::Short { name } => resolve_short(conn, org_id, &name).await?,
            SessionRef::Responsibility { .. } | SessionRef::NotAHandle => None,
        };
        if let Some(resolution) = named {
            return Ok(StoreResolution::Done(resolution));
        }
    }
    // 5. An id prefix.
    Ok(StoreResolution::Done(
        resolve_prefix(conn, org_id, reference, handles).await?,
    ))
}

/// A refusal of `responsibility:<label>` with `code` and `message`.
fn refusal(code: &str, label: &ResponsibilityLabel, message: String) -> ResponsibilityRefusal {
    ResponsibilityRefusal {
        code: code.to_string(),
        message,
        label: label.as_str().to_string(),
        handle: None,
        last_holder: None,
        candidates: Vec::new(),
    }
}

/// The holders of `label` in its sources other than the operator's binding,
/// as [`ah_rest_api_contract::cross_agent_messaging::Directory::resolve`]
/// matches a `by_responsibility` descriptor there: reachable standing agents
/// whose responsibility is the label and reachable people who carry it,
/// compared case-insensitively. Each source fails open (no candidates).
async fn label_in_other_sources(
    sources: &dyn DirectorySources,
    label: &ResponsibilityLabel,
) -> Vec<ResponsibilityCandidate> {
    let mut out = Vec::new();
    for agent in sources.standing_agents().await {
        if agent.reachable && agent.responsibility.eq_ignore_ascii_case(label.as_str()) {
            out.push(ResponsibilityCandidate {
                source: "standing_agent".to_string(),
                session_id: Some(agent.session_id),
                handle: None,
                person: None,
                display_name: Some(agent.display_name),
            });
        }
    }
    for member in sources.org_members().await {
        if member.reachable
            && member
                .responsibilities
                .iter()
                .any(|held| held.eq_ignore_ascii_case(label.as_str()))
        {
            out.push(ResponsibilityCandidate {
                source: "person".to_string(),
                session_id: None,
                handle: None,
                person: Some(member.ah_user_id),
                display_name: Some(member.display_name),
            });
        }
    }
    out
}

/// What the last holder of a bound handle is shown as (SH-AREQ10).
fn last_holder_view(
    last: &Option<(HandleBinding, Option<String>)>,
) -> Option<ResponsibilityLastHolder> {
    last.as_ref().map(|(binding, ended_at)| ResponsibilityLastHolder {
        id: binding.session_id.clone(),
        handle: SessionHandleView::of(&binding.handle).superseded(true),
        ended_at: ended_at.clone(),
    })
}

/// Decide `responsibility:<label>` (SH-AREQ9) from its binding, with who
/// holds the bound handle, and its holders in the other sources:
///
/// * found in more than one place: `409`, every candidate, nothing resolved;
/// * bound only: the handle's live holder, or `410` naming the last one;
/// * found in one other source only: that session, or `422` for a person;
/// * found nowhere: `404`.
fn decide_responsibility(
    label: &ResponsibilityLabel,
    bound: Option<(ResponsibilityBinding, HandleHolder)>,
    others: Vec<ResponsibilityCandidate>,
) -> SessionResolution {
    let refused = |r: ResponsibilityRefusal| SessionResolution::ResponsibilityRefused(Box::new(r));
    match (bound, others.as_slice()) {
        (Some((binding, holder)), []) => match holder {
            HandleHolder::Live(live) => SessionResolution::Found {
                session_id: live.session_id,
                superseded: false,
            },
            HandleHolder::None { last } => {
                let last_holder = last_holder_view(&last);
                let message = match &last_holder {
                    Some(last) => format!(
                        "responsibility `{label}` is bound to `{handle}`, which no live session \
                         holds: it was last held by {id} ({shown}){ended}, and no newer session \
                         has registered with it since",
                        handle = binding.handle_display(),
                        id = last.id,
                        shown = last.handle.display,
                        ended = last
                            .ended_at
                            .as_deref()
                            .map(|at| format!(", which ended at {at}"))
                            .unwrap_or_default(),
                    ),
                    None => format!(
                        "responsibility `{label}` is bound to `{handle}`, which no session has \
                         held",
                        handle = binding.handle_display(),
                    ),
                };
                refused(ResponsibilityRefusal {
                    handle: Some(binding.handle_display()),
                    last_holder,
                    ..refusal(RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE, label, message)
                })
            }
        },
        (Some((binding, holder)), _) => {
            let mut candidates = vec![ResponsibilityCandidate {
                source: "binding".to_string(),
                session_id: match holder {
                    HandleHolder::Live(live) => Some(live.session_id),
                    HandleHolder::None { .. } => None,
                },
                handle: Some(binding.handle_display()),
                person: None,
                display_name: None,
            }];
            candidates.extend(others);
            ambiguous_responsibility(label, candidates)
        }
        (None, []) => refused(refusal(
            RESPONSIBILITY_NOT_BOUND_CODE,
            label,
            format!(
                "responsibility `{label}` is bound to nothing; bind it with \
                 `ah session responsibility bind {label} <qualifier>:<name>`"
            ),
        )),
        (None, [only]) => match &only.session_id {
            Some(session_id) if only.person.is_none() => SessionResolution::Found {
                session_id: session_id.clone(),
                superseded: false,
            },
            _ => refused(ResponsibilityRefusal {
                candidates: others.clone(),
                ..refusal(
                    RESPONSIBILITY_NAMES_A_PERSON_CODE,
                    label,
                    format!(
                        "responsibility `{label}` names a person, not a session: \
                         `responsibility:<label>` names a session or nothing"
                    ),
                )
            }),
        },
        (None, _) => ambiguous_responsibility(label, others),
    }
}

/// The `409` of a label found in more than one source (SH-AREQ9).
fn ambiguous_responsibility(
    label: &ResponsibilityLabel,
    candidates: Vec<ResponsibilityCandidate>,
) -> SessionResolution {
    SessionResolution::ResponsibilityRefused(Box::new(ResponsibilityRefusal {
        candidates,
        ..refusal(
            AMBIGUOUS_RESPONSIBILITY_CODE,
            label,
            format!(
                "responsibility `{label}` is found in more than one source, so it names no one \
                 session; keep the label in one of them"
            ),
        )
    }))
}

/// Whether `session_id` is a session of `tenant`'s store: its own row, or,
/// for a child `<parent>.<suffix>` (which has no row of its own, SH-AREQ1),
/// its parent's. A publisher outside the substrate addresses only a session
/// whose record is its token's tenant's (`specs/Notification-Routing.md`
/// § Publish from outside the substrate, "Which session"); a session a
/// label's other source names may be anyone's.
pub async fn session_of_tenant(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
) -> ah_local_db::Result<bool> {
    let org_id = tenant.org_id().as_str();
    let mut candidates = vec![session_id];
    if let Some((parent, _)) = split_child_session_id(session_id) {
        candidates.push(parent);
    }
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let found = existing_ids(tx.as_mut(), org_id, &candidates).await?;
    tx.commit().await?;
    Ok(!found.is_empty())
}

/// The answer to a refused `responsibility:<label>` reference, from the
/// resolve route and from a `{id}` path: the refusal as the body, under the
/// status its code is answered with.
pub fn responsibility_refusal_response(refusal: ResponsibilityRefusal) -> Response {
    let status = ResponsibilityRefusal::status_for_code(&refusal.code)
        .and_then(|status| StatusCode::from_u16(status).ok())
        .unwrap_or(StatusCode::NOT_FOUND);
    (status, axum::Json(refusal)).into_response()
}

/// The responsibilities `session_id` holds in `tenant` (SH-AREQ9): the
/// labels bound to the handle it holds live, sorted. None for a session
/// that holds no handle live (a superseded or ended one, a child), and none
/// on a store that claims no handles.
pub async fn responsibilities_of(
    db: &Database,
    tenant: &TenantContext,
    context: &ResponsibilityContext,
    session_id: &str,
) -> ah_local_db::Result<Vec<String>> {
    if !serves_handles(db) {
        return Ok(Vec::new());
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let labels = match SessionHandles::current_for(tx.as_mut(), org_id, session_id).await? {
        Some(current) if !current.is_superseded() => context
            .bindings_on(tx.as_mut(), org_id)
            .await?
            .into_iter()
            .filter(|(binding, _)| {
                binding.qualifier == current.handle.qualifier && binding.name == current.handle.name
            })
            .map(|(binding, _)| binding.label.as_str().to_string())
            .collect(),
        _ => Vec::new(),
    };
    tx.commit().await?;
    Ok(labels)
}

/// Every way to read `name` as a parent's name and a child suffix,
/// longest parent first: `review-2.corner-cases` is `review-2` and
/// `corner-cases`. Names may hold `.` themselves, so the whole name is always
/// tried first by the caller.
fn child_readings(name: &SessionName) -> Vec<(SessionName, &str)> {
    let text = name.as_str();
    text.char_indices()
        .rev()
        .filter(|(_, c)| *c == '.')
        .filter_map(|(at, _)| {
            let suffix = &text[at + 1..];
            let parent = SessionName::parse(&text[..at]).ok()?;
            (!suffix.is_empty()).then_some((parent, suffix))
        })
        .collect()
}

/// SH-AREQ7 step 2: the session a full handle names, or `None`.
async fn resolve_full(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    qualifier: &str,
    name: &SessionName,
) -> ah_local_db::Result<Option<SessionResolution>> {
    if let Some(binding) = SessionHandles::resolve_full(conn, org_id, qualifier, name).await? {
        return Ok(Some(found(&binding, None)));
    }
    for (parent, suffix) in child_readings(name) {
        let Some(binding) = SessionHandles::resolve_full(conn, org_id, qualifier, &parent).await?
        else {
            continue;
        };
        let child = format!("{}.{suffix}", binding.session_id);
        if !existing_ids(conn, org_id, &[child.as_str()]).await?.is_empty() {
            return Ok(Some(found(&binding, Some(child))));
        }
    }
    Ok(None)
}

fn found(binding: &HandleBinding, child: Option<String>) -> SessionResolution {
    SessionResolution::Found {
        session_id: child.unwrap_or_else(|| binding.session_id.clone()),
        superseded: binding.is_superseded(),
    }
}

/// One session a short handle may name: the binding in one scope, and the
/// session it addresses (the holder, or its child for a child reading).
struct ShortCandidate {
    binding: HandleBinding,
    session_id: String,
    suffix: Option<String>,
}

/// SH-AREQ7 step 3: the session a short handle names, the candidates when
/// it names several, or `None`.
///
/// The store answers every live holder of the name, one per scope, or, with
/// none live, the one session that held it last
/// ([`SessionHandles::resolve_short`]): one candidate is the answer
/// (superseded when it no longer holds the name live), several are
/// ambiguous.
async fn resolve_short(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    name: &SessionName,
) -> ah_local_db::Result<Option<SessionResolution>> {
    let mut candidates: Vec<ShortCandidate> = SessionHandles::resolve_short(conn, org_id, name)
        .await?
        .into_iter()
        .map(|binding| ShortCandidate {
            session_id: binding.session_id.clone(),
            binding,
            suffix: None,
        })
        .collect();
    if candidates.is_empty() {
        for (parent, suffix) in child_readings(name) {
            let bindings = SessionHandles::resolve_short(conn, org_id, &parent).await?;
            let children: Vec<String> = bindings
                .iter()
                .map(|binding| format!("{}.{suffix}", binding.session_id))
                .collect();
            let existing = existing_ids(
                conn,
                org_id,
                &children.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await?;
            candidates = bindings
                .into_iter()
                .zip(children)
                .filter(|(_, child)| existing.contains_key(child))
                .map(|(binding, child)| ShortCandidate {
                    binding,
                    session_id: child,
                    suffix: Some(suffix.to_string()),
                })
                .collect();
            if !candidates.is_empty() {
                break;
            }
        }
    }
    match candidates.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(SessionResolution::Found {
            session_id: only.session_id.clone(),
            superseded: only.binding.is_superseded(),
        })),
        _ => Ok(Some(SessionResolution::Ambiguous(
            candidates
                .into_iter()
                .map(|candidate| SessionReferenceCandidate {
                    id: candidate.session_id,
                    handle: Some(match candidate.suffix.as_deref() {
                        Some(suffix) => {
                            SessionHandleView::of_child(&candidate.binding.handle, suffix)
                        }
                        None => SessionHandleView::of(&candidate.binding.handle),
                    }),
                })
                .collect(),
        ))),
    }
}

/// Whether the head `arg` (the part before any `.`) prefixes the head of
/// `candidate`: case-insensitively when it is spelled in hex digits and `-`
/// only (an abbreviated UUID, as git matches an abbreviated sha), else
/// exactly. The rule of `specs/CLI/session.md` § Session id prefixes.
fn head_prefixes(arg: &str, candidate: &str) -> bool {
    if arg.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        candidate.get(..arg.len()).is_some_and(|start| start.eq_ignore_ascii_case(arg))
    } else {
        candidate.starts_with(arg)
    }
}

/// SH-AREQ7 step 4: the session a unique id prefix names
/// (`specs/CLI/session.md` § Session id prefixes). A prefix with a `.`
/// matches segment-wise (the head prefixes the parent id, the rest prefixes
/// the suffix); one without prefers top-level ids and matches child ids
/// only when it prefixes no top-level one. Candidates are listed with their
/// handles only where the store claims them (`handles`).
async fn resolve_prefix(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    reference: &str,
    handles: bool,
) -> ah_local_db::Result<SessionResolution> {
    let (head, suffix) = match reference.split_once('.') {
        Some((head, suffix)) => (head, Some(suffix)),
        None => (reference, None),
    };
    if head.chars().count() < SESSION_ID_PREFIX_MIN_LEN || !head.is_ascii() {
        return Ok(SessionResolution::NotFound);
    }
    let mut matches = match suffix {
        None => {
            let direct = prefix_candidates(conn, org_id, head, None, false).await?;
            if direct.is_empty() {
                prefix_candidates(conn, org_id, head, None, true).await?
            } else {
                direct
            }
        }
        Some(wanted) => prefix_candidates(conn, org_id, head, Some(wanted), true).await?,
    };
    match matches.len() {
        0 => Ok(SessionResolution::NotFound),
        1 => Ok(SessionResolution::Found {
            session_id: matches.remove(0),
            superseded: false,
        }),
        _ => {
            let mut views = if handles {
                let ids: Vec<&str> = matches.iter().map(String::as_str).collect();
                handle_views_on(conn, org_id, &ids).await?
            } else {
                HashMap::new()
            };
            Ok(SessionResolution::Ambiguous(
                matches
                    .into_iter()
                    .map(|id| SessionReferenceCandidate {
                        handle: views.remove(&id),
                        id,
                    })
                    .collect(),
            ))
        }
    }
}

/// `text` as a literal inside a `LIKE … ESCAPE '!'` pattern.
fn like_literal(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            '%' | '_' | '!' => vec!['!', c],
            _ => vec![c],
        })
        .collect()
}

/// The ids of `org_id`'s top-level sessions (`children == false`) or child
/// sessions whose head is prefixed by `head` under [`head_prefixes`], and,
/// for children, whose suffix starts with `wanted` when given; at most
/// [`PREFIX_CANDIDATE_LIMIT`], in id order.
///
/// The SQL applies the head rule itself (lowercased for a hex prefix,
/// exact otherwise), so the limit cuts only genuine matches. A suffix is
/// narrowed with `LIKE`, which may admit a few more (case-insensitively on
/// SQLite, and at a later `.` of an id with several), so it is matched
/// again here. The head's length is inlined, not bound: PostgreSQL has no
/// `substr(text, integer, bigint)` for an `i64` bind to resolve to, and the
/// length is this function's own number. Statements compare
/// `CAST(org_id AS TEXT)`, since `sessions.org_id` is a `uuid` on
/// PostgreSQL.
async fn prefix_candidates(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    head: &str,
    wanted: Option<&str>,
    children: bool,
) -> ah_local_db::Result<Vec<String>> {
    let hex = head.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    let (head_match, head_bind) = if hex {
        (
            format!("lower(substr(id, 1, {})) = ?", head.len()),
            head.to_ascii_lowercase(),
        )
    } else {
        (
            format!("substr(id, 1, {}) = ?", head.len()),
            head.to_string(),
        )
    };
    let kind = if children {
        "id LIKE '%.%'"
    } else {
        "id NOT LIKE '%.%'"
    };
    let suffix_match = if wanted.is_some() {
        " AND id LIKE ? ESCAPE '!'"
    } else {
        ""
    };
    let sql = ah_local_db::dialect::portable_conn(
        conn,
        &format!(
            "SELECT id FROM sessions \
              WHERE CAST(org_id AS TEXT) = ? AND {head_match} AND {kind}{suffix_match} \
              ORDER BY id LIMIT {PREFIX_CANDIDATE_LIMIT}"
        ),
    );
    let mut query = sqlx::query(&sql).bind(org_id).bind(head_bind);
    if let Some(wanted) = wanted {
        query = query.bind(format!("%.{}%", like_literal(wanted)));
    }
    let mut ids = Vec::new();
    for row in query.fetch_all(&mut *conn).await? {
        let id: String = row.try_get("id")?;
        let (id_head, id_suffix) = match id.split_once('.') {
            Some((id_head, id_suffix)) => (id_head, Some(id_suffix)),
            None => (id.as_str(), None),
        };
        let suffix_ok = match (wanted, id_suffix) {
            (Some(wanted), Some(present)) => present.starts_with(wanted),
            (None, present) => present.is_some() == children,
            (Some(_), None) => false,
        };
        if head_prefixes(head, id_head) && suffix_ok {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// The ids of `ids` that are sessions of `org_id`, with their status.
async fn existing_ids(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    ids: &[&str],
) -> ah_local_db::Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(IN_LIST_CHUNK) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = ah_local_db::dialect::portable_conn(
            conn,
            &format!(
                "SELECT id, status FROM sessions \
                  WHERE CAST(org_id AS TEXT) = ? AND id IN ({placeholders})"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(*id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            out.insert(row.try_get("id")?, row.try_get("status")?);
        }
    }
    Ok(out)
}

/// The `409` answer to a reference naming every one of `candidates`
/// (SH-AREQ7), from the resolve route and from an ambiguous `{id}`.
pub fn ambiguous_reference_response(candidates: Vec<SessionReferenceCandidate>) -> Response {
    (
        StatusCode::CONFLICT,
        axum::Json(AmbiguousSessionReference::new(candidates)),
    )
        .into_response()
}

/// A `responsibility:<label>` `{id}` reference that names no one session
/// (SH-AREQ9), left on the request by [`resolve_session_path_reference`] for
/// the session authorization layer to answer once the caller is
/// authenticated, so an unauthenticated caller learns nothing from it.
#[derive(Debug, Clone)]
pub struct RefusedSessionPath(pub ResponsibilityRefusal);

/// The `{id}` reference of a session path as the caller sent it, left on a
/// request whose path [`resolve_session_path_reference`] rewrote to the id it
/// names: an answer about the session that the caller may not see (the
/// authorization layer's not-found) names this, never the id it resolved to.
#[derive(Debug, Clone)]
pub struct SentSessionReference(pub String);

/// An ambiguous `{id}` path reference, left unresolved on the request by
/// [`resolve_session_path_reference`] for the session authorization layer to
/// decide once the caller is authenticated
/// (`handlers::sessions::session_team_scope_middleware`): it keeps the
/// candidates the caller may address, then answers `404` for none, `409` for
/// several, and for one sends the request on to that session
/// ([`Self::readdress`]).
#[derive(Clone)]
pub struct AmbiguousSessionPath {
    /// Every session the reference names, with its handle.
    pub candidates: Vec<SessionReferenceCandidate>,
    /// The reference as sent.
    pub reference: String,
    /// The rest of the path after `{id}`.
    tail: String,
    /// The request's extensions as the path resolver received it, before
    /// the router and the layers inside it added theirs (the matched path,
    /// the `{id}` capture, the tenant): the request routed again starts from
    /// these, since the router extends a capture it finds rather than
    /// replacing it.
    entry_extensions: axum::http::Extensions,
    /// The application below the path resolver, to route the request again
    /// once its path names one session. `Next` is not `Sync`, which a
    /// request extension must be, hence the mutex; it is only ever cloned
    /// out of it.
    router: std::sync::Arc<std::sync::Mutex<Next>>,
}

impl std::fmt::Debug for AmbiguousSessionPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AmbiguousSessionPath")
            .field("candidates", &self.candidates)
            .field("reference", &self.reference)
            .field("tail", &self.tail)
            .finish_non_exhaustive()
    }
}

impl AmbiguousSessionPath {
    /// Route `req` again with its `{id}` replaced by `session_id`, the one
    /// candidate the caller may address.
    ///
    /// The router has already matched the request and fixed its `{id}`
    /// capture to the reference, so the request is sent through it once
    /// more, with the extensions it arrived with: the layers inside it
    /// (authentication, tenant, rate limit) run again on the rewritten path,
    /// which is what makes the authorization of that session the ordinary
    /// one. The resolver itself is outside, so this cannot loop. An id that
    /// cannot be written into a path is answered as not found under the
    /// reference.
    pub async fn readdress(self, req: Request, session_id: &str) -> Response {
        let (mut parts, body) = req.into_parts();
        parts.extensions = self.entry_extensions;
        let mut req = Request::from_parts(parts, body);
        if !rewrite_session_path(&mut req, session_id, &self.tail) {
            return crate::error::ServerError::SessionNotFound(self.reference).into_response();
        }
        req.extensions_mut().insert(SentSessionReference(self.reference));
        let router = self.router.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        router.run(req).await
    }
}

/// The routes under `/api/v1/sessions/` whose first segment is not a session.
const STATIC_SESSION_SEGMENTS: [&str; 2] = ["resolve", "import"];

/// The static routes two segments deep under `/api/v1/sessions/`, whose first
/// segment is no session reference either: the held lookup of the import
/// (`POST /api/v1/sessions/import/held`).
const STATIC_SESSION_PATHS: [&str; 1] = ["import/held"];

/// The routes under `/api/v1/sessions/{id}` through which a machine
/// addresses its session by the id it chose: its registration and its
/// recording uploads (a daemon resumes an upload from what `append`
/// acknowledges, so no other recording route takes part in it). Resolving
/// them could register or append to a different session; the recording's
/// read routes resolve like every other.
const ID_AS_SENT_TAILS: [&str; 3] = ["/direct", "/recording/append", "/recording/finalize"];

/// Whether `id` already has the shape of a full session id, a canonical
/// hyphenated UUID optionally followed by `.<suffix>`: such an id is used as
/// given without a lookup, so the common request pays nothing.
fn is_full_uuid_id(id: &str) -> bool {
    let head = id.split_once('.').map_or(id, |(head, _)| head);
    head.len() == 36
        && head.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Whether `id` can be written into a path segment as it is.
fn is_plain_path_segment(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The `{id}` reference of a `/api/v1/sessions/{id}[/…]` path, decoded,
/// with the rest of the path; `None` for any other path and for the routes
/// that must see the id exactly as sent ([`ID_AS_SENT_TAILS`]).
fn session_path_reference(path: &str) -> Option<(String, &str)> {
    let rest = path.strip_prefix("/api/v1/sessions/")?;
    if STATIC_SESSION_PATHS.contains(&rest) {
        return None;
    }
    let (segment, tail) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    if segment.is_empty() || (tail.is_empty() && STATIC_SESSION_SEGMENTS.contains(&segment)) {
        return None;
    }
    if ID_AS_SENT_TAILS.contains(&tail) {
        return None;
    }
    let decoded = urlencoding::decode(segment).ok()?.into_owned();
    (!is_full_uuid_id(&decoded)).then_some((decoded, tail))
}

/// Replace the `{id}` of `req`'s session path with `session_id`, keeping
/// `tail` and the query. `false`, leaving the request as it was, when the id
/// cannot be written into a path or the result does not parse.
fn rewrite_session_path(req: &mut Request, session_id: &str, tail: &str) -> bool {
    if !is_plain_path_segment(session_id) {
        return false;
    }
    let query = req.uri().query().map(|query| format!("?{query}")).unwrap_or_default();
    let rewritten = format!("/api/v1/sessions/{session_id}{tail}{query}");
    let mut parts = req.uri().clone().into_parts();
    match rewritten.parse() {
        Ok(path_and_query) => {
            parts.path_and_query = Some(path_and_query);
            match Uri::from_parts(parts) {
                Ok(uri) => {
                    *req.uri_mut() = uri;
                    true
                }
                Err(error) => {
                    tracing::warn!(%error, "a resolved session path does not form a URI");
                    false
                }
            }
        }
        Err(error) => {
            tracing::warn!(%error, "a resolved session path does not parse");
            false
        }
    }
}

/// Middleware that lets every `/api/v1/sessions/{id}/…` route take a handle
/// or an id prefix where it takes a session id (SH-AREQ7), in one place.
///
/// It runs before routing, wrapped around the whole application
/// ([`crate::server`]), because a route's `{id}` capture is fixed once the
/// router has matched it: rewriting the request's path is the only way the
/// handlers, and the authorization layers before them, see the resolved id.
/// A reference that resolves to another id is replaced by that id, the
/// reference as sent kept on the request ([`SentSessionReference`]); an
/// ambiguous one is left as sent with its candidates attached
/// ([`AmbiguousSessionPath`]), which the session authorization layer decides
/// after authenticating the caller, among the candidates that caller may
/// address, so an unauthenticated caller learns nothing from it. A reference
/// naming nothing passes unchanged and meets the route's own not-found
/// answer; one the store failed to read is answered with that failure.
///
/// Single-user servers only: every request there is the default tenant's,
/// so the reference can be resolved before the tenant middleware has run.
/// A multi-tenant server's tenant is known only after authentication, and
/// its store claims no handles yet (milestone M7).
pub async fn resolve_session_path_reference(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return next.run(req).await;
    }
    let Some((reference, tail)) = session_path_reference(req.uri().path()) else {
        return next.run(req).await;
    };
    let tail = tail.to_string();
    // HHP-M6: a session the roster holds under exactly this id resolves to
    // it (an id that exists as given is never rewritten, `resolve_on`), with
    // no read: a restart's batch of stream opens takes no connection here.
    // It waits for the startup seed, bounded (`roster::await_seed`).
    if let Some(topics) = state.session_store.active_sessions() {
        crate::roster::await_seed(&topics).await;
    }
    if crate::handlers::sessions::roster_holds_tenant_row(
        &state,
        &TenantContext::default(),
        &reference,
    ) {
        return next.run(req).await;
    }
    // A session row under exactly this id, read on the read pool (HHP-M6).
    let default_org = TenantContext::default();
    if let Some(Some(_)) =
        crate::wait_state::card_row_of(&state, default_org.org_id().as_ref(), &reference, true)
            .await
    {
        return next.run(req).await;
    }
    let tenant = TenantContext::default();
    let context = ResponsibilityContext::of(&state, &tenant);
    match resolve_reference_with(&state.db, &tenant, &reference, &context).await {
        Ok(SessionResolution::Found { session_id, .. }) if session_id != reference => {
            if rewrite_session_path(&mut req, &session_id, &tail) {
                req.extensions_mut().insert(SentSessionReference(reference));
            }
        }
        Ok(SessionResolution::ResponsibilityRefused(refusal)) => {
            req.extensions_mut().insert(RefusedSessionPath(*refusal));
        }
        Ok(SessionResolution::Ambiguous(candidates)) => {
            let ambiguous = AmbiguousSessionPath {
                candidates,
                reference,
                tail,
                entry_extensions: req.extensions().clone(),
                router: std::sync::Arc::new(std::sync::Mutex::new(next.clone())),
            };
            req.extensions_mut().insert(ambiguous);
        }
        Ok(_) => {}
        // A store that could not answer has not shown that the reference
        // names nothing. The route still runs on the reference as sent (it
        // may serve it without the store: a connected server's session, one
        // held in memory, and it authenticates the caller), but its `404` is
        // answered `503`: answering `404` there reported a session that
        // exists as missing (`specs/REST-Service/API.md` § Get Session). The
        // store's error stays in the log and out of the answer.
        Err(error) => {
            tracing::warn!(%error, "a session path reference could not be resolved");
            let response = next.run(req).await;
            if response.status() == StatusCode::NOT_FOUND {
                return crate::error::ServerError::ServiceUnavailable(format!(
                    "the session reference `{reference}` could not be read: the session store did not answer"
                ))
                .into_response();
            }
            return response;
        }
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log file for `test`, holding what it checked; its path is in every
    /// assertion message.
    fn test_log(test: &str, contents: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("ah-rest-server-{test}-{}.log", std::process::id()));
        let _ = std::fs::write(&path, contents);
        format!("test log: {}", path.display())
    }

    #[test]
    fn only_session_paths_with_a_non_uuid_reference_are_resolved() {
        let uuid = "420a67fa-1c2d-4e5f-8a9b-0c1d2e3f4a5b";
        let hint = test_log(
            "session-path-reference",
            "checks which /api/v1/sessions/{id} paths are resolved before routing\n",
        );
        assert_eq!(
            session_path_reference("/api/v1/sessions/host%3Afix-parser/events"),
            Some(("host:fix-parser".to_string(), "/events")),
            "{hint}"
        );
        assert_eq!(
            session_path_reference("/api/v1/sessions/@fix-parser"),
            Some(("@fix-parser".to_string(), "")),
            "{hint}"
        );
        for unchanged in [
            format!("/api/v1/sessions/{uuid}"),
            format!("/api/v1/sessions/{uuid}.corner-cases/logs"),
            "/api/v1/sessions/resolve".to_string(),
            "/api/v1/sessions/import".to_string(),
            "/api/v1/sessions/import/held".to_string(),
            "/api/v1/sessions/s-1/direct".to_string(),
            "/api/v1/sessions/s-1/recording/append".to_string(),
            "/api/v1/sessions".to_string(),
            "/api/v1/tasks/x".to_string(),
        ] {
            assert_eq!(
                session_path_reference(&unchanged),
                None,
                "{unchanged}; {hint}"
            );
        }
    }

    /// SH-AREQ7: only the routes a daemon uploads a recording through by its
    /// own id keep the `{id}` as sent; the recording's read routes take a
    /// handle like every other route.
    #[test]
    fn sh_areq7_only_upload_routes_keep_the_id_as_sent() {
        let hint = test_log(
            "session-path-reference-recording",
            "checks which /api/v1/sessions/{id}/recording paths are resolved\n",
        );
        for tail in [
            "/recording",
            "/recording/moments",
            "/recording/seek",
            "/recording/history",
        ] {
            assert_eq!(
                session_path_reference(&format!("/api/v1/sessions/@fix-parser{tail}")),
                Some(("@fix-parser".to_string(), tail)),
                "{tail}; {hint}"
            );
        }
        for tail in ["/direct", "/recording/append", "/recording/finalize"] {
            assert_eq!(
                session_path_reference(&format!("/api/v1/sessions/@fix-parser{tail}")),
                None,
                "{tail}; {hint}"
            );
        }
    }

    #[test]
    fn a_dotted_name_reads_as_each_parent_and_suffix() {
        let name = SessionName::parse("review-2.corner-cases").unwrap();
        let readings: Vec<(String, &str)> = child_readings(&name)
            .into_iter()
            .map(|(parent, suffix)| (parent.to_string(), suffix))
            .collect();
        let hint = test_log("child-readings", &format!("{readings:?}\n"));
        assert_eq!(
            readings,
            [("review-2".to_string(), "corner-cases")],
            "{hint}"
        );
    }
}
