// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This machine's **enrollment record** of a workspace: where configuration
//! resolution learns which workspace-file revision is enrolled
//! (`specs/Workspace-Repositories.md` §"Identity", §"Configuration source and
//! precedence").
//!
//! # Where enrollment state lives
//!
//! - **On a server** the workspace catalog (`workspaces` in the server's
//!   database) is the authority. Enrolling, registering and unenrolling go
//!   through its REST API, which decides who may (workspace-administration
//!   permission on the owning team) and refuses an identity another team holds.
//! - **On a developer machine** the same catalog table in the local database
//!   (the daemon database, `ah_local_db::Database::default_daemon_path`) holds
//!   this machine's record of each workspace enrolled here: an offline
//!   enrollment as `provisional` until it is registered with a server, and a
//!   server enrollment as the server answered it. `ah workspace enroll`,
//!   `register` and `unenroll` write it only after the server (when there is
//!   one) accepted the change, recording the enrollment they requested, and
//!   `ah workspace show` refreshes it from the server. A server named by the
//!   checkout's own configuration (the untrusted repository scopes) is never
//!   used for either: it could answer that any revision is enrolled.
//!
//! Configuration resolution reads the local record ([`local_enrollment`]),
//! keyed by the `ws_<ULID>` identity in `.ah-workspace`. Which server applies
//! is itself configuration, so the first resolution never contacts one; when
//! that resolution names a server the invoking user chose, the DB workspace
//! layer is fetched from it and its answer refreshes this record before the
//! final resolution ([`crate::workspace_db_layer`]). A server named by the
//! checkout itself is never asked: it could vouch for any revision. The record
//! is outside the checkout, so a repository cannot enroll itself by committing
//! a file.

use ah_core::workspace::{Workspace, WorkspaceIdKind};
use ah_local_db::{
    AcceptedSource, CatalogConflict, CatalogWorkspace, DEFAULT_TENANT_ID, Database, EnrollOutcome,
    Enrollment, EnrollmentState, SourceKind, UnenrollOutcome, WorkspaceCatalog,
};
use ah_rest_api_contract::{Workspace as CatalogEntry, WorkspaceEnrollmentState};
use anyhow::{Context as _, Result, bail};
use config_core::workspace_file::{EnrolledSource, SourceLocator, SourceRevision};

/// The organization every local catalog row belongs to: a local installation
/// is single-user, organization-level, with no teams.
const LOCAL_ORG: &str = DEFAULT_TENANT_ID;

/// Open the local database when it exists, without creating it: a machine
/// that never enrolled anything has no record, and reading configuration must
/// not create state.
async fn open_existing_local_db() -> Result<Option<Database>> {
    let path = Database::default_daemon_path().context("locate the local database")?;
    if !path.is_file() {
        return Ok(None);
    }
    let db = Database::open_sqlite_path(&path, &Default::default())
        .await
        .with_context(|| format!("open the local database {}", path.display()))?;
    Ok(Some(db))
}

/// Open (creating when needed) the local database.
async fn open_local_db() -> Result<Database> {
    let path = Database::default_daemon_path().context("locate the local database")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create the local state directory {}", parent.display()))?;
    }
    Database::open_sqlite_path(&path, &Default::default())
        .await
        .with_context(|| format!("open the local database {}", path.display()))
}

/// This machine's record of workspace `uid`, if it has one.
pub async fn local_record(uid: &str) -> Result<Option<CatalogWorkspace>> {
    let Some(db) = open_existing_local_db().await? else {
        return Ok(None);
    };
    let mut tx = db.begin_tenant_tx(LOCAL_ORG).await?;
    let record = WorkspaceCatalog::get(tx.as_mut(), LOCAL_ORG, uid).await?;
    tx.commit().await?;
    Ok(record)
}

/// Every workspace this machine has a record of, by name.
pub async fn local_records() -> Result<Vec<CatalogWorkspace>> {
    let Some(db) = open_existing_local_db().await? else {
        return Ok(Vec::new());
    };
    let mut tx = db.begin_tenant_tx(LOCAL_ORG).await?;
    let records = WorkspaceCatalog::list(tx.as_mut(), LOCAL_ORG, None).await?;
    tx.commit().await?;
    Ok(records)
}

/// The principal a local, offline enrollment records: the local user.
pub fn local_principal() -> String {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok()
        .filter(|user| !user.is_empty())
        .unwrap_or_else(|| "local-user".to_string());
    format!("local:{user}")
}

/// The configuration scope that named the catalog server, when it is a scope
/// the checkout supplies (the untrusted tier). `None` when the invoking user
/// named it (a flag or an environment variable) or administratively authored
/// configuration did. Follows the precedence of
/// [`crate::rest_cli::resolve_target_endpoint`]; a configured server whose
/// provenance is unknown counts as named by the checkout (fail closed).
///
/// Such a server is never asked to vouch for an enrollment, nor to supply the
/// DB workspace layer: it could answer that any revision is enrolled, and a
/// DB layer carries the configured trust tier.
pub fn checkout_named_server(
    target: &crate::rest_cli::RestTargetArgs,
    config: &crate::config::Config,
    provenance: &config_core::provenance::Provenance,
) -> Option<&'static str> {
    use ah_config_types::policy_floor::ConfigScopeTier;
    if crate::rest_cli::direct_api_base_url_for(target).is_some() || target.remote_server.is_some()
    {
        return None;
    }
    let key = if config.startup().remote_server.is_some() {
        "remote-server"
    } else if config.network().service_base_url.is_some() {
        "service-base-url"
    } else {
        // `AH_REMOTE_SERVER` / `AH_REST_BASE_URL`: the invoking user's environment.
        return None;
    };
    match provenance.winner.get(key) {
        Some(scope) if provenance.trust_tier(*scope) != ConfigScopeTier::Untrusted => None,
        Some(scope) => Some(scope.policy_tag()),
        None => Some("unknown"),
    }
}

/// Whether this machine's record of `uid` already says what the server's
/// `entry` says: the same enrollment state in force (or none in force) at the
/// same accepted source and revision.
pub fn record_matches_entry(record: Option<&CatalogWorkspace>, entry: &CatalogEntry) -> bool {
    let enrolled_on_server = entry.enrollment.state == WorkspaceEnrollmentState::Enrolled;
    let answered = accepted_source_of(entry).ok().flatten();
    match record {
        Some(record) if record.enrollment.state == EnrollmentState::Enrolled => {
            enrolled_on_server && record.enrollment.source.as_ref() == answered.as_ref()
        }
        Some(record) if record.enrollment.state.is_active() => false,
        _ => !enrolled_on_server,
    }
}

/// The enrolled source recorded for `workspace` on this machine, for the
/// workspace-file trust decision.
///
/// `None` — untrusted — for a workspace without an `.ah-workspace` identity,
/// without a record, with a revoked enrollment, or enrolled with no revision
/// (a `db-only` source, or a root source that had no committed file). A record
/// that is there and cannot be read or interpreted is untrusted too: an unknown
/// answer must cost trust, never grant it.
///
/// # Errors
///
/// The record cannot be read or interpreted. This is reported here.
///
/// Synchronous, because configuration resolution is. The read runs on a
/// short-lived thread with its own runtime, so it works from inside or outside
/// an async context.
pub fn local_enrollment(workspace: &Workspace) -> Result<Option<EnrolledSource>> {
    if workspace.id_kind != WorkspaceIdKind::Enrolled {
        return Ok(None);
    }
    let uid = workspace.id.clone();
    let read = std::thread::scope(|scope| {
        scope
            .spawn(move || -> Result<Option<CatalogWorkspace>> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("build a runtime to read the enrollment record")?;
                runtime.block_on(local_record(&uid))
            })
            .join()
    });
    let enrolled = match read {
        Ok(record) => record.and_then(|record| match &record {
            Some(record) => interpreted_source(record),
            None => Ok(None),
        }),
        Err(_) => Err(anyhow::anyhow!("the reader panicked")),
    };
    if let Err(error) = &enrolled {
        warn_unreadable(&workspace.id, &format!("{error:#}"));
    }
    enrolled
}

/// [`enrolled_source`], where a revision in force that is no commit id is an
/// error and not the same as no revision.
fn interpreted_source(record: &CatalogWorkspace) -> Result<Option<EnrolledSource>> {
    if let Some(revision) =
        record.enrollment.active_source().and_then(|source| source.revision.as_deref())
    {
        SourceRevision::parse(revision).context("interpret the enrolled revision")?;
    }
    Ok(enrolled_source(record))
}

/// The enrolled workspace a task launched from `dir` names
/// (`CreateTaskRequest.workspace.id`; `specs/Execution-Profiles.md`
/// § "Caller adapters"): the `.ah-workspace` identity of the workspace `dir`
/// belongs to, when this machine's record of it is in force (enrolled or
/// provisional). The local daemon's catalog is that record's table, so the
/// local daemon knows every identity this answers.
///
/// `None` for an unenrolled workspace (a path-derived id names nothing in a
/// catalog), a revoked enrollment, or a record that cannot be read — the last
/// reported, because the launch then resolves no DB workspace layer.
pub async fn enrolled_workspace_id(dir: &std::path::Path) -> Option<String> {
    let workspace = ah_core::workspace::detect_workspace(dir)?;
    if workspace.id_kind != WorkspaceIdKind::Enrolled {
        return None;
    }
    match local_record(&workspace.id).await {
        Ok(Some(record)) if record.enrollment.state.is_active() => Some(record.uid),
        Ok(_) => None,
        Err(error) => {
            warn_unreadable(&workspace.id, &format!("{error:#}"));
            None
        }
    }
}

/// The `workspace` a task launched from `dir` sends (`CreateTaskRequest.workspace`;
/// `specs/Execution-Profiles.md` § "Admission", callers): the enrolled
/// workspace's identity when the task goes to the LOCAL daemon (`local`), whose
/// catalog is this machine's record of it ([`enrolled_workspace_id`]); `None`
/// otherwise. A remote server is not told an identity it may not hold.
///
/// Shared by every CLI caller that creates a task (`ah task`, the workflow
/// task of `ah exec`), so they name the workspace the same way.
pub async fn launch_workspace(
    dir: &std::path::Path,
    local: bool,
) -> Option<ah_rest_api_contract::WorkspaceConfig> {
    if !local {
        return None;
    }
    enrolled_workspace_id(dir)
        .await
        .map(|uid| ah_rest_api_contract::WorkspaceConfig {
            id: Some(uid),
            snapshot_preference: Vec::new(),
        })
}

/// The trust input of a record: its accepted source and revision while the
/// enrollment is in force.
pub fn enrolled_source(record: &CatalogWorkspace) -> Option<EnrolledSource> {
    let source = record.enrollment.active_source()?;
    let (Some(repository), Some(path), Some(revision)) =
        (&source.repository, &source.path, &source.revision)
    else {
        return None;
    };
    Some(EnrolledSource {
        locator: SourceLocator {
            repository: repository.clone(),
            path: path.clone(),
        },
        revision: SourceRevision::parse(revision).ok()?,
    })
}

/// Report, once per process per workspace, an enrollment record that could
/// not be read. Standard error, because configuration is resolved before
/// logging exists.
fn warn_unreadable(uid: &str, reason: &str) {
    use std::io::Write as _;
    static REPORTED: std::sync::Mutex<Option<std::collections::BTreeSet<String>>> =
        std::sync::Mutex::new(None);
    let fresh = {
        let mut guard = match REPORTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get_or_insert_with(Default::default).insert(uid.to_string())
    };
    if fresh {
        let _ = writeln!(
            std::io::stderr().lock(),
            "warning: the enrollment record of workspace {uid} could not be read, so its \
             workspace file is untrusted: {reason}"
        );
    }
}

/// Record an enrollment of workspace `uid` in the local database: an offline
/// enrollment (`provisional`) or a server's answer (`enrolled`).
pub async fn record_local_enrollment(
    uid: &str,
    name: &str,
    source: &AcceptedSource,
    principal: &str,
    state: EnrollmentState,
) -> Result<CatalogWorkspace> {
    let db = open_local_db().await?;
    let mut tx = db.begin_tenant_tx(LOCAL_ORG).await?;
    let outcome = WorkspaceCatalog::enroll(
        tx.as_mut(),
        LOCAL_ORG,
        None,
        uid,
        Enrollment {
            name,
            source,
            principal,
            state,
        },
    )
    .await?;
    let workspace = match outcome {
        EnrollOutcome::Enrolled { workspace, .. } => *workspace,
        EnrollOutcome::Conflict(CatalogConflict::NameTaken) => bail!(
            "another workspace enrolled on this machine is already named {name:?}; choose \
             another name with --name"
        ),
        // The local catalog has no teams, so an identity cannot be held by
        // another one.
        EnrollOutcome::Conflict(CatalogConflict::IdBoundElsewhere) => {
            bail!("workspace {uid} is recorded on this machine under another owner")
        }
    };
    tx.commit().await?;
    Ok(workspace)
}

/// Revoke this machine's record of workspace `uid`. Returns whether an
/// enrollment in force was revoked.
pub async fn revoke_local_enrollment(uid: &str, principal: &str) -> Result<bool> {
    let Some(db) = open_existing_local_db().await? else {
        return Ok(false);
    };
    let mut tx = db.begin_tenant_tx(LOCAL_ORG).await?;
    let outcome = WorkspaceCatalog::unenroll(tx.as_mut(), LOCAL_ORG, uid, principal).await?;
    tx.commit().await?;
    Ok(matches!(outcome, UnenrollOutcome::Unenrolled(_)))
}

/// Delete this machine's record of workspace `uid`. Returns whether there was
/// one. Sessions that referenced it keep naming it by identity.
pub async fn delete_local_record(uid: &str) -> Result<bool> {
    let Some(db) = open_existing_local_db().await? else {
        return Ok(false);
    };
    let mut tx = db.begin_tenant_tx(LOCAL_ORG).await?;
    let deleted = WorkspaceCatalog::delete(tx.as_mut(), LOCAL_ORG, uid).await?;
    tx.commit().await?;
    Ok(deleted.is_some())
}

/// The accepted source a catalog entry from the server describes.
pub fn accepted_source_of(entry: &CatalogEntry) -> Result<Option<AcceptedSource>> {
    let Some(source) = &entry.enrollment.source else {
        return Ok(None);
    };
    Ok(Some(AcceptedSource {
        kind: SourceKind::parse(&source.kind)
            .map_err(|error| anyhow::anyhow!("the server answered {error}"))?,
        repository: source.repository.clone(),
        path: source.path.clone(),
        revision: entry.enrollment.revision.clone(),
        materializer: source.materializer.clone(),
    }))
}

/// Record the enrollment a server just accepted for `uid` at `requested`:
/// what `ah workspace enroll` and `register` asked for, and not whatever the
/// server answered. The answer must be that very enrollment — the identity,
/// the enrolled state, the source and the revision — or nothing is recorded:
/// a server that answers with another revision must not make this machine
/// trust it.
pub async fn record_server_enrollment(
    uid: &str,
    entry: &CatalogEntry,
    requested: &AcceptedSource,
) -> Result<CatalogWorkspace> {
    if let Some(mismatch) = enrollment_mismatch(uid, entry, requested)? {
        bail!(
            "the server answered a different enrollment than the one requested ({mismatch}); \
             nothing was recorded on this machine"
        );
    }
    let enrolled_by = entry.enrollment.enrolled_by.as_deref().unwrap_or("server");
    record_local_enrollment(
        uid,
        &entry.name,
        requested,
        enrolled_by,
        EnrollmentState::Enrolled,
    )
    .await
}

/// What differs between the server's answer and the enrollment of `uid` at
/// `requested`, if anything.
pub fn enrollment_mismatch(
    uid: &str,
    entry: &CatalogEntry,
    requested: &AcceptedSource,
) -> Result<Option<String>> {
    if entry.id != uid {
        return Ok(Some(format!("workspace {} instead of {uid}", entry.id)));
    }
    if entry.enrollment.state != WorkspaceEnrollmentState::Enrolled {
        return Ok(Some(format!("state {:?}", entry.enrollment.state)));
    }
    let answered = accepted_source_of(entry)?;
    if answered.as_ref() != Some(requested) {
        return Ok(Some(format!("source {answered:?}")));
    }
    Ok(None)
}

/// Make this machine's record of `uid` agree with the server's answer for it
/// (`ah workspace show`): an enrolled workspace is recorded at the server's
/// accepted source and revision, and any other state revokes the local record.
/// The caller asks only a server the invoking user or administratively authored
/// configuration named, never one the checkout named. An answer about another
/// identity is refused.
pub async fn refresh_from_server_entry(
    uid: &str,
    entry: &CatalogEntry,
    principal: &str,
) -> Result<()> {
    if entry.id != uid {
        bail!(
            "the server answered for workspace {} when asked for {uid}",
            entry.id
        );
    }
    match (entry.enrollment.state, accepted_source_of(entry)?) {
        (WorkspaceEnrollmentState::Enrolled, Some(source)) => {
            let enrolled_by = entry.enrollment.enrolled_by.as_deref().unwrap_or(principal);
            record_local_enrollment(
                uid,
                &entry.name,
                &source,
                enrolled_by,
                EnrollmentState::Enrolled,
            )
            .await?;
        }
        _ => {
            revoke_local_enrollment(uid, principal).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{WorkspaceEnrollment, WorkspaceSourceRef};

    const UID: &str = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6";

    fn requested() -> AcceptedSource {
        AcceptedSource {
            kind: SourceKind::Root,
            repository: Some(".".to_string()),
            path: Some(".agents/workspace.toml".to_string()),
            revision: Some("1".repeat(40)),
            materializer: None,
        }
    }

    fn answer(id: &str, state: WorkspaceEnrollmentState, revision: &str) -> CatalogEntry {
        CatalogEntry {
            id: id.to_string(),
            name: "ws".to_string(),
            team_id: None,
            created_at: "2026-10-11T00:00:00Z".to_string(),
            enrollment: WorkspaceEnrollment {
                state,
                source: Some(WorkspaceSourceRef {
                    kind: "root".to_string(),
                    repository: Some(".".to_string()),
                    path: Some(".agents/workspace.toml".to_string()),
                    materializer: None,
                }),
                revision: Some(revision.to_string()),
                enrolled_by: Some("admin".to_string()),
                enrolled_at: Some("2026-10-11T00:00:00Z".to_string()),
                unenrolled_by: None,
                unenrolled_at: None,
            },
        }
    }

    /// `enroll` and `register` record what they asked for, and only when the
    /// server's answer is that very enrollment: a server answering with another
    /// revision, identity or state must not make this machine trust anything.
    #[test]
    #[serial_test::parallel(env)]
    fn a_server_answer_must_be_the_requested_enrollment() {
        let requested = requested();
        let same = answer(UID, WorkspaceEnrollmentState::Enrolled, &"1".repeat(40));
        assert_eq!(
            enrollment_mismatch(UID, &same, &requested).expect("compare"),
            None,
            "control: the requested enrollment is accepted"
        );
        for (label, entry) in [
            (
                "another revision",
                answer(UID, WorkspaceEnrollmentState::Enrolled, &"2".repeat(40)),
            ),
            (
                "another identity",
                answer(
                    "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W7",
                    WorkspaceEnrollmentState::Enrolled,
                    &"1".repeat(40),
                ),
            ),
            (
                "not enrolled",
                answer(UID, WorkspaceEnrollmentState::Unenrolled, &"1".repeat(40)),
            ),
        ] {
            assert!(
                enrollment_mismatch(UID, &entry, &requested).expect("compare").is_some(),
                "{label} was accepted"
            );
        }
    }
}
