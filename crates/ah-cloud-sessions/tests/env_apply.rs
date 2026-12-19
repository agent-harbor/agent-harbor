// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M4 verification `env_apply_is_idempotent`
//! (`milestones/2026-12-15-Cloud-Environments.milestones.org`): applying an
//! unchanged declaration twice calls the service's write path once.
//!
//! # Mocks
//!
//! The service is [`CountingService`], a `CloudService` that counts its write
//! path: no service has a write path yet (Claude Code's is a CENV-M0 probe,
//! the others are CENV-M5..M8), and the property under test is the core's
//! decision to call it. Everything else is real: the golden declaration, the
//! renderer, the digest, and the binding store on disk.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_cloud_sessions::cloud_service::{
    Account, Answer, Binding, CloudService, Cursor, EnvironmentRef, PendingRequest,
    ServiceCapabilities, ServiceError, ServiceEvent, SessionRef, TaskResult, TaskSpec, UserMessage,
    unsupported,
};
use ah_cloud_sessions::{
    ApplyOutcome, BindingStore, Declaration, Drift, RenderedEnvironment, ServiceId, binding,
    render, resolve_access,
};

/// Counts `apply_environment` calls; every other call is unsupported.
struct CountingService {
    id: ServiceId,
    writes: AtomicUsize,
}

impl CountingService {
    fn new(id: ServiceId) -> Self {
        Self {
            id,
            writes: AtomicUsize::new(0),
        }
    }

    fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl CloudService for CountingService {
    fn id(&self) -> ServiceId {
        self.id
    }

    fn capabilities(&self) -> ServiceCapabilities {
        ServiceCapabilities {
            apply_environment: true,
            ..ServiceCapabilities::default()
        }
    }

    async fn list_environments(&self, _: &Account) -> Result<Vec<EnvironmentRef>, ServiceError> {
        Err(unsupported(self.id, "list environments", "fixture"))
    }

    async fn apply_environment(
        &self,
        acct: &Account,
        rendered: &RenderedEnvironment,
        current: Option<&Binding>,
    ) -> Result<Binding, ServiceError> {
        let n = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Binding {
            service: self.id,
            account: acct.0.clone(),
            environment: rendered.environment.clone(),
            // An update keeps the environment's id; a first write makes one.
            environment_id: current
                .map(|b| b.environment_id.clone())
                .unwrap_or_else(|| format!("env_{n}")),
            digest: String::new(),
            applied_at_ms: 0,
            allow_unfit: false,
        })
    }

    async fn launch(
        &self,
        _: &Account,
        _: &Binding,
        _: &TaskSpec,
    ) -> Result<SessionRef, ServiceError> {
        Err(unsupported(self.id, "launch", "fixture"))
    }

    async fn poll(
        &self,
        _: &SessionRef,
        _: Cursor,
    ) -> Result<(Vec<ServiceEvent>, Cursor), ServiceError> {
        Err(unsupported(self.id, "follow a task", "fixture"))
    }

    async fn send(&self, _: &SessionRef, _: &UserMessage) -> Result<(), ServiceError> {
        Err(unsupported(self.id, "send a message", "fixture"))
    }

    async fn answer(
        &self,
        _: &SessionRef,
        _: &PendingRequest,
        _: Answer,
    ) -> Result<(), ServiceError> {
        Err(unsupported(self.id, "answer a request", "fixture"))
    }

    async fn result(&self, _: &SessionRef) -> Result<TaskResult, ServiceError> {
        Err(unsupported(self.id, "read a result", "fixture"))
    }
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rendered(text: &str, service: ServiceId) -> RenderedEnvironment {
    let decl = Declaration::parse(text).unwrap();
    let env = decl.environment("reprobuild").unwrap();
    let access = resolve_access(env, decl.family_of(env), service, &crate_dir()).unwrap();
    render(service, env, &access).unwrap()
}

fn fixture() -> String {
    std::fs::read_to_string(crate_dir().join("tests/fixtures/cloud-environments.toml")).unwrap()
}

#[tokio::test]
async fn env_apply_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));
    let service = CountingService::new(ServiceId::Cursor);
    let acct = Account("work".into());
    let first = rendered(&fixture(), ServiceId::Cursor);

    // Not applied yet: drift says so, and a dry run writes nothing.
    assert_eq!(binding::drift(&first, None), Drift::NotApplied);
    let dry = binding::apply(&service, &store, &acct, &first, true, false, 1).await.unwrap();
    assert!(
        matches!(dry, ApplyOutcome::WouldApply { current: None, .. }),
        "{dry:?}"
    );
    assert_eq!(service.writes(), 0, "a dry run never calls the write path");
    assert!(
        store.load().unwrap().is_empty(),
        "a dry run records no binding"
    );

    // The first apply writes once and records the digest.
    let applied = binding::apply(&service, &store, &acct, &first, false, false, 10).await.unwrap();
    let ApplyOutcome::Applied { binding: written } = applied else {
        panic!("expected a write, got {applied:?}");
    };
    assert_eq!(service.writes(), 1);
    assert_eq!(written.digest, first.digest());
    assert_eq!(written.applied_at_ms, 10);
    assert_eq!(
        store.get(ServiceId::Cursor, "work", "reprobuild").unwrap(),
        Some(written.clone())
    );

    // The unchanged declaration, rendered again and applied again: no write.
    let again = rendered(&fixture(), ServiceId::Cursor);
    let second = binding::apply(&service, &store, &acct, &again, false, false, 20).await.unwrap();
    assert_eq!(
        second,
        ApplyOutcome::Unchanged {
            binding: written.clone()
        }
    );
    assert_eq!(
        service.writes(),
        1,
        "an unchanged digest never calls the write path"
    );
    assert_eq!(binding::drift(&again, Some(&written)), Drift::InSync);

    // Negative control: a changed value is drift, and the next apply writes
    // once more, keeping the environment's id.
    let changed = rendered(
        &fixture().replace(
            "\"repro hooks ensure --vcs\"",
            "\"repro hooks ensure --vcs\", \"just warm\"",
        ),
        ServiceId::Cursor,
    );
    assert_eq!(binding::drift(&changed, Some(&written)), Drift::Drifted);
    let third = binding::apply(&service, &store, &acct, &changed, false, true, 30)
        .await
        .unwrap();
    let ApplyOutcome::Applied { binding: rewritten } = third else {
        panic!("expected a write, got {third:?}");
    };
    assert_eq!(service.writes(), 2);
    assert_eq!(rewritten.environment_id, written.environment_id);
    assert!(
        rewritten.allow_unfit,
        "--allow-unfit is recorded on the binding (CENV-D7)"
    );

    // Bindings are keyed by service and account: another account is its own.
    let other = binding::apply(
        &service,
        &store,
        &Account("home".into()),
        &changed,
        false,
        false,
        40,
    )
    .await
    .unwrap();
    assert!(matches!(other, ApplyOutcome::Applied { .. }));
    assert_eq!(service.writes(), 3);
    assert_eq!(store.load().unwrap().len(), 2);
}

#[tokio::test]
async fn a_failed_write_records_no_binding() {
    let dir = tempfile::tempdir().unwrap();
    let store = BindingStore::at(dir.path().join("bindings.json"));
    let planned = ah_cloud_sessions::cloud_service::PlannedService(ServiceId::Copilot);
    let err = binding::apply(
        &planned,
        &store,
        &Account("work".into()),
        &rendered(&fixture(), ServiceId::Copilot),
        false,
        false,
        1,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("CENV-M6"), "{err}");
    assert!(store.load().unwrap().is_empty());
}

#[test]
fn binding_store_refuses_an_unknown_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bindings.json");
    std::fs::write(&path, r#"{"version": 9, "bindings": []}"#).unwrap();
    let err = BindingStore::at(&path).load().unwrap_err();
    assert!(err.to_string().contains("unknown version 9"), "{err}");
}
