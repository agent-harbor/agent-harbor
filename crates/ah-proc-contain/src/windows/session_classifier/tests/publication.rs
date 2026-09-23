// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Publication barriers exercise the production writer and common production
//! reader, using only explicit fixture inventories. No global corrupt records.

use super::*;
use std::sync::mpsc;
use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, WAIT_OBJECT_0};

const WITNESS_TEST: &str = "windows::session_classifier::tests::publication::test_windows_classifier_witness_publication_is_immutable_and_retryable";
const PUBLICATION_CRASH: &str = "windows::session_classifier::tests::publication::test_windows_classifier_publication_crash_keeps_committed_records_complete";
const STEPS: [PublicationStep; 4] = [
    PublicationStep::StagedHeader,
    PublicationStep::StagedComplete,
    PublicationStep::Linked,
    PublicationStep::Committed,
];

fn receive<T>(receiver: &mpsc::Receiver<T>) -> io::Result<T> {
    receiver.recv_timeout(Duration::from_secs(10)).map_err(io::Error::other)
}

fn check_protection(path: &Path) -> TestResult {
    assert!(
        OpenOptions::new().write(true).open(path).is_err(),
        "write allowed: {}",
        path.display()
    );
    assert!(
        std::fs::remove_file(path).is_err(),
        "remove allowed: {}",
        path.display()
    );
    assert!(
        std::fs::rename(path, path.with_extension("renamed")).is_err(),
        "rename allowed: {}",
        path.display()
    );
    Ok(())
}

fn assert_files_absent(record: &Path) -> TestResult {
    let witness = witness_path(record)?;
    for path in [
        record.to_path_buf(),
        staging_path(record)?,
        witness.clone(),
        staging_path(&witness)?,
    ] {
        assert!(
            !path.try_exists()?,
            "exact publication remains: {}",
            path.display()
        );
    }
    Ok(())
}

fn scope_record(root: &Path) -> TestResult<PrivateScopeRecord> {
    Ok(PrivateWorkloadScope::new([root.to_path_buf()])?.into_record())
}

/// The owner is an actual retained anonymous kill-on-close Job. The only
/// injected error is before Resume, so the exact root has never executed.
fn suspended_root(test: &str, directory: &Path) -> TestResult<WindowsCommandSpawnError> {
    let result = WindowsCommandJob::spawn_with(
        fixture_command(test, "unexpected-root", directory)?,
        |step| {
            if step == StartStep::Resume {
                Err(io::Error::other("hold exact suspended fixture"))
            } else {
                Ok(())
            }
        },
    );
    match result {
        Err(error) if error.pending.is_some() => Ok(error),
        Err(error) => Err(error.into()),
        Ok(child) => {
            child.control.terminate_and_wait(Duration::from_secs(10))?;
            Err("suspended fixture unexpectedly resumed".into())
        }
    }
}

fn root_handle(error: &WindowsCommandSpawnError) -> TestResult<OwnedHandle> {
    Ok(error.pending.as_ref().ok_or("suspended owner absent")?.1.root.try_clone()?)
}

fn assign_suspended(classifier: &SessionClassifier, root: &OwnedHandle) -> TestResult {
    if unsafe { AssignProcessToJobObject(classifier.handle.as_raw_handle(), root.as_raw_handle()) }
        == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn unexpected_root() -> TestResult<bool> {
    if std::env::var(ROLE).as_deref() != Ok("unexpected-root") {
        return Ok(false);
    }
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).ok_or("fixture directory missing")?);
    std::fs::write(directory.join("root-executed"), b"unexpected resume")?;
    Err("publication fixture root must stay suspended".into())
}

#[test]
fn test_windows_classifier_initial_publication_is_invisible_until_complete() -> TestResult {
    let mut log = Evidence::new("initial-publication")?;
    let root = log.directory.join("work-root");
    std::fs::create_dir(&root)?;
    let inventory = root.join("inventory");
    let private = scope_record(&root)?;
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let publisher_inventory = inventory.clone();
    let mut classifier = std::thread::scope(|threads| -> TestResult<SessionClassifier> {
        let publisher = threads.spawn(move || {
            SessionClassifier::publish_with_scope_at(
                &publisher_inventory,
                Some(private),
                |step, publication| {
                    ready_tx
                        .send((step, publication.path.clone(), publication.staging.clone()))
                        .map_err(io::Error::other)?;
                    receive(&release_rx)
                },
            )
        });
        for expected in STEPS {
            let (step, record, staging) = receive(&ready_rx)?;
            assert_eq!(step, expected);
            check_protection(&staging)?;
            assert!(std::fs::rename(&root, root.with_extension("renamed")).is_err());
            for _ in 0..16 {
                assert!(!inspect_inventory(&inventory)?);
                assert_eq!(
                    record.try_exists()?,
                    matches!(step, PublicationStep::Linked | PublicationStep::Committed)
                );
                if step == PublicationStep::Committed {
                    assert!(
                        !read_registered_record(&record)?
                            .1
                            .ok_or("declaration absent")?
                            .has_witness()
                    );
                    check_protection(&record)?;
                }
            }
            log.record(format!(
                "step={step:?}; actual concurrent inventory reads=16; protected staging={}",
                staging.display()
            ))?;
            release_tx.send(())?;
        }
        Ok(publisher.join().map_err(|_| "publisher panicked")??)
    })?;
    let record = classifier.record.clone();
    classifier.confirm_retirement()?;
    assert_files_absent(&record)?;
    drop(classifier);
    std::fs::remove_dir_all(&root)?;
    assert!(!root.try_exists()?);
    log.record("no allocation; both exact hard-link names removed; work root absent")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_classifier_witness_publication_is_immutable_and_retryable() -> TestResult {
    if unexpected_root()? {
        return Ok(());
    }
    let mut log = Evidence::new("witness-publication")?;
    let root_directory = log.directory.join("work-root");
    std::fs::create_dir(&root_directory)?;
    let inventory = root_directory.join("inventory");
    let mut classifier =
        SessionClassifier::publish_with_scope(&inventory, Some(scope_record(&root_directory)?))?;
    let record = classifier.record.clone();
    let original = std::fs::read(&record)?;
    let owner = suspended_root(WITNESS_TEST, &log.directory)?;
    let root = root_handle(&owner)?;
    assign_suspended(&classifier, &root)?;
    classifier.execution_allocated();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut classifier = std::thread::scope(|threads| -> TestResult<SessionClassifier> {
        let publisher = threads.spawn(move || {
            let result = classifier.publish_root_at(&root, |step, publication| {
                ready_tx
                    .send((step, publication.path.clone(), publication.staging.clone()))
                    .map_err(io::Error::other)?;
                receive(&release_rx)
            });
            (classifier, result)
        });
        for expected in STEPS {
            let (step, witness, staging) = receive(&ready_rx)?;
            assert_eq!(step, expected);
            check_protection(&record)?;
            check_protection(&staging)?;
            for _ in 0..16 {
                assert_eq!(std::fs::read(&record)?, original);
                assert!(!inspect_inventory(&inventory)?);
                let effective = read_registered_record(&record)?.1.ok_or("scope absent")?;
                assert_eq!(
                    effective.has_witness(),
                    matches!(step, PublicationStep::Linked | PublicationStep::Committed)
                );
                // This is the old v1 interpretation: it still declares the
                // exact roots/Job, but cannot grant witness-based admission.
                assert!(
                    !read_record_file(&record, &record)?
                        .1
                        .ok_or("old declaration absent")?
                        .has_witness()
                );
                assert_eq!(
                    witness.try_exists()?,
                    matches!(step, PublicationStep::Linked | PublicationStep::Committed)
                );
            }
            if step == PublicationStep::Committed {
                check_protection(&witness)?;
                test_validate_witness(&record)?;
            }
            log.record(format!("step={step:?}; concurrent readers=16; base immutable; effective witness complete={}", step == PublicationStep::Committed))?;
            release_tx.send(())?;
        }
        let (classifier, result) = publisher.join().map_err(|_| "publisher panicked")?;
        result?;
        Ok(classifier)
    })?;
    let root = root_handle(&owner)?;
    assert!(
        classifier.publish_root(&root).is_err(),
        "second witness write must reject"
    );
    assert!(!log.directory.join("root-executed").try_exists()?);
    let witness = witness_path(&record)?;
    let blocker = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&witness)?;
    owner.retire(Duration::from_secs(10))?;
    assert_eq!(
        unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert!(
        query_members(
            classifier.handle.as_raw_handle(),
            Instant::now() + Duration::from_secs(1)
        )?
        .is_empty()
    );
    assert_eq!(
        classifier.confirm_retirement().unwrap_err().raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32)
    );
    assert!(!classifier.retirement_confirmed());
    assert!(!classifier.directory_locks.is_empty());
    assert!(record.try_exists()?);
    assert!(staging_path(&record)?.try_exists()?);
    assert!(witness.try_exists()?);
    assert!(staging_path(&witness)?.try_exists()?);
    assert!(std::fs::rename(&root_directory, root_directory.with_extension("renamed")).is_err());
    drop(blocker);
    classifier.confirm_retirement()?;
    classifier.confirm_retirement()?;
    assert_files_absent(&record)?;
    drop(classifier);
    std::fs::remove_dir_all(&root_directory)?;
    assert!(!root_directory.try_exists()?);
    log.record("exact suspended process signalled and classifier empty before cleanup; blocked witness retained all names/namespace; retry removed all four names; root absent")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_classifier_companion_uncertainty_and_legacy_records() -> TestResult {
    let mut log = Evidence::new("companion-uncertainty")?;
    let root_directory = log.directory.join("work-root");
    std::fs::create_dir(&root_directory)?;
    let inventory = root_directory.join("inventory");
    let declaration = scope_record(&root_directory)?;
    let mut classifier =
        SessionClassifier::publish_with_scope(&inventory, Some(declaration.clone()))?;
    let record = classifier.record.clone();
    let witness = witness_path(&record)?;
    std::fs::create_dir(witness.parent().ok_or("witness parent absent")?)?;
    let owner = suspended_root(WITNESS_TEST, &log.directory)?;
    let root = root_handle(&owner)?;
    let mut completed = declaration.clone();
    completed.record_suspended_root(&root)?;
    let id = record.file_stem().and_then(|id| id.to_str()).ok_or("id absent")?;
    let valid = format!(
        "{CONTENT_PREFIX}{id}\n{}",
        serde_json::to_string(&completed)?
    );
    for data in [
        String::new(),
        CONTENT_PREFIX.into(),
        format!("{CONTENT_PREFIX}{id}\n{{"),
        format!(
            "{CONTENT_PREFIX}{}\n{}",
            uuid::Uuid::new_v4(),
            serde_json::to_string(&completed)?
        ),
    ] {
        std::fs::write(&witness, data)?;
        assert!(read_registered_record(&record).is_err());
        assert!(inspect_inventory(&inventory).is_err());
        log.record("committed malformed/mismatched companion rejected")?;
    }
    std::fs::write(&witness, &valid)?;
    assert!(
        read_registered_record(&record)?
            .1
            .ok_or("effective record absent")?
            .has_witness()
    );
    let denied = OpenOptions::new().read(true).share_mode(0).open(&witness)?;
    assert!(read_registered_record(&record).is_err());
    drop(denied);
    let mut other = scope_record(&log.directory)?;
    other.record_suspended_root(&root)?;
    std::fs::write(
        &witness,
        format!("{CONTENT_PREFIX}{id}\n{}", serde_json::to_string(&other)?),
    )?;
    assert!(
        read_registered_record(&record).is_err(),
        "companion must not broaden roots"
    );
    std::fs::remove_file(&witness)?;
    assert!(!read_registered_record(&record)?.1.ok_or("declaration absent")?.has_witness());
    // A separate explicit fixture holds a genuine embedded-v1 record. Both
    // mechanisms together are rejected even if the payloads are identical.
    let legacy = root_directory.join("legacy");
    std::fs::create_dir(&legacy)?;
    let legacy_record = legacy.join(record.file_name().ok_or("filename absent")?);
    std::fs::write(&legacy_record, &valid)?;
    assert_eq!(read_registered_record(&legacy_record)?.1, Some(completed));
    let legacy_witness = witness_path(&legacy_record)?;
    std::fs::create_dir(legacy_witness.parent().ok_or("legacy witness parent absent")?)?;
    std::fs::write(&legacy_witness, &valid)?;
    assert!(read_registered_record(&legacy_record).is_err());
    let enumerated = std::fs::read_dir(&inventory)?.next().ok_or("declaration entry absent")??;
    owner.retire(Duration::from_secs(10))?;
    assert_eq!(
        unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    classifier.confirm_retirement()?;
    assert_eq!(
        read_registered_record(&enumerated.path()).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    log.record("enumerated-before-retirement open remains NotFound uncertainty; this reproduced race does not causally attribute historical OS2 failures")?;
    drop(classifier);
    std::fs::remove_dir_all(&root_directory)?;
    assert!(!root_directory.try_exists()?);
    log.record("old v1 embedded witness accepted; duplicate mechanism, malformed, wrong identity, expanded roots and unreadable companion denied; actual process retired; root absent")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_classifier_publication_crash_keeps_committed_records_complete() -> TestResult {
    if unexpected_root()? {
        return Ok(());
    }
    if std::env::var(ROLE).as_deref() == Ok("publisher") {
        let directory =
            PathBuf::from(std::env::var_os(DIRECTORY).ok_or("fixture directory missing")?);
        let mut log = Evidence::in_directory(directory.clone(), "publisher")?;
        let mode = std::env::var("AH_PUBLICATION_PHASE")?;
        let stage = std::env::var("AH_PUBLICATION_STAGE")?;
        let work = directory.join("work-root");
        let inventory = work.join("inventory");
        let declaration = scope_record(&work)?;
        let hold = |step: PublicationStep,
                    publication: &ProtectedRecord,
                    base: &Path,
                    pid: Option<u32>|
         -> io::Result<()> {
            if format!("{step:?}") != stage {
                return Ok(());
            }
            let receipt = serde_json::json!({"base":base,"stage":step_name(step),"root":pid});
            std::fs::write(
                directory.join("ready.pending"),
                serde_json::to_vec(&receipt).map_err(io::Error::other)?,
            )?;
            std::fs::rename(directory.join("ready.pending"), directory.join("ready"))?;
            assert!(publication.staging.exists());
            wait_file(&directory.join("release"))
                .map_err(|error| io::Error::other(error.to_string()))
        };
        if mode == "initial" {
            let _classifier = SessionClassifier::publish_with_scope_at(
                &inventory,
                Some(declaration),
                |step, publication| hold(step, publication, &publication.path, None),
            )?;
        } else {
            let mut classifier =
                SessionClassifier::publish_with_scope(&inventory, Some(declaration))?;
            let owner = suspended_root(PUBLICATION_CRASH, &directory)?;
            let root = root_handle(&owner)?;
            assign_suspended(&classifier, &root)?;
            classifier.execution_allocated();
            let base = classifier.record.clone();
            let pid = unsafe {
                windows_sys::Win32::System::Threading::GetProcessId(root.as_raw_handle())
            };
            classifier.publish_root_at(&root, |step, publication| {
                hold(step, publication, &base, Some(pid))
            })?;
            owner.retire(Duration::from_secs(10))?;
            classifier.confirm_retirement()?;
        }
        log.record("publisher unexpectedly left crash barrier")?;
        return Err("parent did not terminate publisher at held boundary".into());
    }
    let mut log = Evidence::new("publication-crash")?;
    for mode in ["initial", "witness"] {
        for stage in STEPS {
            let directory = log.directory.join(format!("{mode}-{stage:?}"));
            std::fs::create_dir(&directory)?;
            let work = directory.join("work-root");
            std::fs::create_dir(&work)?;
            let mut command = fixture_command(PUBLICATION_CRASH, "publisher", &directory)?;
            command
                .env("AH_PUBLICATION_PHASE", mode)
                .env("AH_PUBLICATION_STAGE", format!("{stage:?}"));
            let publisher = guard_spawn(WindowsCommandJob::spawn(command))?;
            wait_file(&directory.join("ready"))?;
            let receipt: serde_json::Value =
                serde_json::from_slice(&std::fs::read(directory.join("ready"))?)?;
            assert_eq!(receipt["stage"], step_name(stage));
            let record = PathBuf::from(receipt["base"].as_str().ok_or("record absent")?);
            let mut query = None;
            let mut root = None;
            if mode == "witness" {
                let name = read_registered_name(&record)?;
                let classifier =
                    owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) })?;
                let pid = receipt["root"].as_u64().ok_or("root absent")? as u32;
                let process = owned(unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                        0,
                        pid,
                    )
                })?;
                let mut member = 0;
                assert_ne!(
                    unsafe {
                        IsProcessInJob(
                            process.as_raw_handle(),
                            classifier.as_raw_handle(),
                            &mut member,
                        )
                    },
                    0
                );
                assert_ne!(member, 0);
                assert_eq!(
                    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
                query = Some(classifier);
                root = Some(process);
            } else {
                assert!(receipt["root"].is_null());
            }
            for _ in 0..16 {
                assert!(!inspect_inventory(&work.join("inventory"))?);
            }
            assert!(!directory.join("root-executed").try_exists()?);
            // Kill only the exact retained publisher process. The containing
            // outer Job is still held, so it cannot mask inner kill-on-close.
            let spawner = &publisher.0.control.1.root;
            assert_ne!(unsafe { TerminateProcess(spawner.as_raw_handle(), 37) }, 0);
            wait_until(spawner, Instant::now() + Duration::from_secs(10))?;
            if let Some(root) = &root {
                wait_until(root, Instant::now() + Duration::from_secs(10))?;
            }
            if let Some(query) = &query {
                assert!(
                    query_members(
                        query.as_raw_handle(),
                        Instant::now() + Duration::from_secs(1)
                    )?
                    .is_empty()
                );
            }
            assert!(!inspect_inventory(&work.join("inventory"))?);
            assert!(!directory.join("root-executed").try_exists()?);
            if mode == "witness" && stage == PublicationStep::Committed {
                test_validate_witness(&record)?;
            }
            let retirement = if mode == "witness" {
                "exact suspended root signalled and query empty before outer fallback"
            } else {
                "initial declaration only; no root allocation"
            };
            log.record(format!("{mode}/{stage:?}: actual publisher termination; {retirement}; committed inventory complete"))?;
            publisher.0.control.terminate_and_wait(Duration::from_secs(10))?;
            test_remove_publication(&record)?;
            assert_files_absent(&record)?;
            drop(root);
            drop(query);
            std::fs::remove_dir_all(&work)?;
            assert!(!work.try_exists()?);
        }
    }
    log.record("all eight crash windows: exact native retirement and work-root absence; no age/global cleanup")?;
    log.passed = true;
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Returned(PublicationStep),
    Disappear,
    Substitute,
    SubstituteLocked,
    Reparse,
}

fn inject_fault(
    fault: Fault,
    step: PublicationStep,
    publication: &ProtectedRecord,
    blocker: &mut Option<File>,
) -> io::Result<()> {
    match fault {
        Fault::Returned(target) if target == step => Err(io::Error::from_raw_os_error(1234)),
        Fault::Disappear | Fault::Substitute | Fault::SubstituteLocked | Fault::Reparse
            if step == PublicationStep::Linked =>
        {
            // The final alias is complete but not yet pinned. This deliberate
            // fixture-only mutation must prevent return to allocation/resume.
            std::fs::remove_file(&publication.path)?;
            if matches!(fault, Fault::Substitute | Fault::SubstituteLocked) {
                std::fs::write(&publication.path, b"foreign fixture sentinel")?;
            }
            if matches!(fault, Fault::SubstituteLocked) {
                *blocker =
                    Some(OpenOptions::new().read(true).share_mode(0).open(&publication.path)?);
            }
            if matches!(fault, Fault::Reparse) {
                // Rust requests unprivileged symlink creation on Windows.
                // Missing host capability is an explicit failure, never a skip
                // or an attempt to elevate/change the machine configuration.
                std::os::windows::fs::symlink_file(&publication.staging, &publication.path)
                    .map_err(|error| {
                        io::Error::new(
                            error.kind(),
                            format!("unprivileged reparse fixture unavailable: {error}"),
                        )
                    })?;
                let original = file_identity(
                    publication
                        .lock
                        .as_ref()
                        .ok_or_else(|| io::Error::other("staging lock absent"))?,
                )?;
                // Positive control: following this actual replacement reaches
                // the original file, so identity comparison alone is unsound.
                let followed = File::open(&publication.path)?;
                assert_eq!(file_identity(&followed)?, original);
                drop(followed);
                let named = OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(&publication.path)?;
                assert_ne!(file_identity(&named)?, original);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[test]
fn test_windows_classifier_publication_errors_never_release_execution_or_foreign_files()
-> TestResult {
    let mut log = Evidence::new("publication-returned-errors")?;
    let root_directory = log.directory.join("work-root");
    std::fs::create_dir(&root_directory)?;
    let faults = STEPS.into_iter().map(Fault::Returned).chain([
        Fault::Disappear,
        Fault::Substitute,
        Fault::SubstituteLocked,
        Fault::Reparse,
    ]);
    for (index, fault) in faults.enumerate() {
        for witness in [false, true] {
            let inventory = root_directory.join(format!("inventory-{index}-{witness}"));
            let declaration = scope_record(&root_directory)?;
            let mut captured = None;
            let mut blocker = None;
            if witness {
                let mut classifier =
                    SessionClassifier::publish_with_scope(&inventory, Some(declaration))?;
                let record = classifier.record.clone();
                let before = std::fs::read(&record)?;
                let owner_logs = log.directory.join(format!("owner-{index}"));
                std::fs::create_dir(&owner_logs)?;
                let owner = suspended_root(WITNESS_TEST, &owner_logs)?;
                let root = root_handle(&owner)?;
                assign_suspended(&classifier, &root)?;
                classifier.execution_allocated();
                let failure = classifier
                    .publish_root_at(&root, |step, publication| {
                        captured = Some((publication.path.clone(), publication.staging.clone()));
                        inject_fault(fault, step, publication, &mut blocker)
                    })
                    .unwrap_err();
                assert_eq!(
                    unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
                assert!(!owner_logs.join("root-executed").try_exists()?);
                assert_eq!(std::fs::read(&record)?, before);
                check_protection(&record)?;
                assert!(!classifier.retirement_confirmed());
                assert!(!classifier.directory_locks.is_empty());
                owner.retire(Duration::from_secs(10))?;
                assert_eq!(
                    unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
                    WAIT_OBJECT_0
                );
                assert!(
                    query_members(
                        classifier.handle.as_raw_handle(),
                        Instant::now() + Duration::from_secs(1)
                    )?
                    .is_empty()
                );
                if blocker.is_some() {
                    assert!(classifier.confirm_retirement().is_err());
                    assert!(!classifier.retirement_confirmed());
                    assert!(!classifier.directory_locks.is_empty());
                    assert!(
                        classifier
                            .witness
                            .as_ref()
                            .ok_or("witness cleanup state lost")?
                            .staging
                            .try_exists()?
                    );
                    blocker.take();
                }
                classifier.confirm_retirement()?;
                drop(classifier);
                log.record(format!("witness fault={fault:?}; error={failure}; base remained protected; exact root/Job retired before cleanup"))?;
            } else {
                let failure = SessionClassifier::publish_with_scope_at(
                    &inventory,
                    Some(declaration),
                    |step, publication| {
                        captured = Some((publication.path.clone(), publication.staging.clone()));
                        inject_fault(fault, step, publication, &mut blocker)
                    },
                )
                .unwrap_err();
                if blocker.is_some() {
                    let (_, staging) = captured.as_ref().ok_or("publication boundary absent")?;
                    assert!(
                        staging.try_exists()?,
                        "uncertain cleanup must retain owned staging"
                    );
                    assert!(failure.to_string().contains("cleanup retained"));
                    blocker.take();
                    // No execution was allocated. The test owns this exact
                    // retained staging fixture; the error names its path.
                    std::fs::remove_file(staging)?;
                }
                log.record(format!(
                    "initial fault={fault:?}; error={failure}; no allocation possible"
                ))?;
            }
            let (target, staging) = captured.ok_or("publication boundary absent")?;
            assert!(!staging.try_exists()?, "owned staging cleanup lost");
            if matches!(fault, Fault::Substitute | Fault::SubstituteLocked) {
                assert_eq!(std::fs::read(&target)?, b"foreign fixture sentinel");
                // This sentinel was created by this exact test, not a host
                // object. Only the fixture removes it after proving retention.
                std::fs::remove_file(&target)?;
            }
            if matches!(fault, Fault::Reparse) {
                // The retained replacement now dangles because our own staging
                // was retired. try_exists alone would miss accidental deletion.
                assert!(std::fs::symlink_metadata(&target)?.file_type().is_symlink());
                std::fs::remove_file(&target)?;
            }
            assert!(!target.try_exists()?);
        }
    }
    std::fs::remove_dir_all(&root_directory)?;
    assert!(!root_directory.try_exists()?);
    log.record("all returned-error/disappearance/substitution cases reject before allocation/resume, preserve foreign bytes, retire exact ownership, and leave no work root")?;
    log.passed = true;
    Ok(())
}

fn step_name(step: PublicationStep) -> &'static str {
    match step {
        PublicationStep::StagedHeader => "header",
        PublicationStep::StagedComplete => "complete",
        PublicationStep::Linked => "linked",
        PublicationStep::Committed => "committed",
    }
}

/// A failed retirement releases publication handles. Neither original alias
/// may then authorize deleting a different file installed before the retry.
#[test]
fn test_windows_classifier_retirement_retry_preserves_replaced_aliases() -> TestResult {
    let mut log = Evidence::new("retirement-retry-replacement")?;
    let work = log.directory.join("work-root");
    std::fs::create_dir(&work)?;
    let mut preserved = Vec::new();
    for replace_staging in [false, true] {
        let inventory = work.join(format!("inventory-{replace_staging}"));
        let mut classifier = SessionClassifier::publish_with_scope(&inventory, None)?;
        let record = classifier.record.clone();
        let staging = staging_path(&record)?;
        let replaced = if replace_staging { &staging } else { &record };
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&record)?;
        assert_eq!(
            classifier.confirm_retirement().unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
        assert!(!classifier.retirement_confirmed());
        // No process was allocated. Once the foreign reader releases its
        // handle, a benign namespace writer can replace either exact alias.
        drop(blocker);
        std::fs::remove_file(replaced)?;
        let sentinel = b"foreign replacement between retirement attempts";
        std::fs::write(replaced, sentinel)?;
        let retry = classifier.confirm_retirement();
        let survived = std::fs::read(replaced).is_ok_and(|bytes| bytes == sentinel);
        log.record(format!(
            "replace_staging={replace_staging}; retry={retry:?}; foreign_survived={survived}"
        ))?;
        preserved.push(survived);
        drop(classifier);
        // All fixture files are test-owned; native execution never existed.
        // Preserve the diagnostic while reclaiming only this exact work root.
        for alias in [&record, &staging] {
            match std::fs::remove_file(alias) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    std::fs::remove_dir_all(&work)?;
    assert!(!work.try_exists()?);
    assert_eq!(
        preserved,
        vec![true, true],
        "retirement retry removed foreign alias bytes"
    );
    log.passed = true;
    Ok(())
}

fn release_publication_for_retry(classifier: &mut SessionClassifier) -> TestResult {
    let blocker = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&classifier.record)?;
    assert_eq!(
        classifier.confirm_retirement().unwrap_err().raw_os_error(),
        Some(ERROR_SHARING_VIOLATION as i32)
    );
    assert!(!classifier.retirement_confirmed());
    assert!(classifier.record_lock.retirement_anchor.is_some());
    drop(blocker);
    Ok(())
}

/// Resolve one alias, encounter genuine sharing contention on the other, then
/// recreate the resolved name. Neither absence nor earlier ownership permits a
/// retry to touch that new file. No process is allocated in this cleanup matrix.
#[test]
fn test_windows_classifier_partial_retirement_never_revisits_resolved_aliases() -> TestResult {
    let mut log = Evidence::new("partial-retirement")?;
    let work = log.directory.join("work-root");
    std::fs::create_dir(&work)?;
    let sentinel = b"new owner after alias resolution";
    for first in ["owned", "absent", "foreign"] {
        let mut classifier = SessionClassifier::publish_with_scope(&work.join(first), None)?;
        let record = classifier.record.clone();
        let staging = staging_path(&record)?;
        if first != "owned" {
            release_publication_for_retry(&mut classifier)?;
            std::fs::remove_file(&record)?;
            if first == "foreign" {
                std::fs::write(&record, sentinel)?;
            }
        }
        let mut blocker = None;
        let first_attempt = classifier.record_lock.remove_at(|step, path| {
            if step == RemovalStep::Verified {
                // The exact handle used for deletion already pins this name.
                // Actual kernel replacement attempts cannot win a path race.
                assert_eq!(
                    std::fs::remove_file(path).unwrap_err().raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION as i32)
                );
                assert_eq!(
                    std::fs::rename(path, path.with_extension("moved")).unwrap_err().raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION as i32)
                );
            }
            if step == RemovalStep::Resolved && path == record {
                if first == "foreign" {
                    assert_eq!(std::fs::read(path)?, sentinel);
                } else {
                    assert!(
                        !path.try_exists()?,
                        "resolved link must already be absent while identity anchor lives"
                    );
                }
                blocker = Some(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&staging)?,
                );
            }
            Ok(())
        });
        assert_eq!(
            first_attempt.unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
        assert!(!classifier.record_lock.committed);
        assert!(classifier.record_lock.staging_pending);
        assert!(classifier.record_lock.retirement_anchor.is_some());
        assert!(!classifier.retirement_confirmed());
        std::fs::write(&record, sentinel)?;
        drop(blocker);
        classifier.confirm_retirement()?;
        assert!(classifier.retirement_confirmed());
        assert!(classifier.record_lock.retirement_anchor.is_none());
        assert_eq!(std::fs::read(&record)?, sentinel);
        assert!(!staging.try_exists()?);
        log.record(format!("first={first}; second=sharing-violation; recreated final preserved; staging retired; anchor released"))?;
        drop(classifier);
        std::fs::remove_file(&record)?;
    }

    // An error after the last successful unlink must not retain the identity
    // anchor forever or revisit either name when the caller retries.
    let mut classifier = SessionClassifier::publish_with_scope(&work.join("last-boundary"), None)?;
    let record = classifier.record.clone();
    let staging = staging_path(&record)?;
    assert!(
        classifier
            .record_lock
            .remove_at(|step, path| {
                if step == RemovalStep::Resolved && path == staging {
                    Err(io::Error::other("returned error after last alias resolved"))
                } else {
                    Ok(())
                }
            })
            .is_err()
    );
    assert!(!classifier.record_lock.committed && !classifier.record_lock.staging_pending);
    assert!(classifier.record_lock.retirement_anchor.is_some());
    for path in [&record, &staging] {
        assert!(!path.try_exists()?);
        std::fs::write(path, sentinel)?;
    }
    classifier.confirm_retirement()?;
    assert!(classifier.record_lock.retirement_anchor.is_none());
    drop(classifier);
    for path in [&record, &staging] {
        assert_eq!(std::fs::read(path)?, sentinel);
        std::fs::remove_file(path)?;
    }
    std::fs::remove_dir_all(&work)?;
    assert!(!work.try_exists()?);
    log.record("last-resolved returned error retried without touching recreated aliases; exact work root absent")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_classifier_retirement_rejects_reparse_and_retains_uncertain_aliases() -> TestResult
{
    let mut log = Evidence::new("retirement-reparse-uncertainty")?;
    let work = log.directory.join("work-root");
    std::fs::create_dir(&work)?;
    let sentinel = b"unreadable foreign alias is not retirement authority";
    for replace_staging in [false, true] {
        for reparse in [false, true] {
            let mut classifier = SessionClassifier::publish_with_scope(
                &work.join(format!("{replace_staging}-{reparse}")),
                None,
            )?;
            let record = classifier.record.clone();
            let staging = staging_path(&record)?;
            let (replaced, other) = if replace_staging {
                (&staging, &record)
            } else {
                (&record, &staging)
            };
            release_publication_for_retry(&mut classifier)?;
            std::fs::remove_file(replaced)?;
            if reparse {
                std::os::windows::fs::symlink_file(other, replaced)?;
                let followed = File::open(replaced)?;
                let named = OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(replaced)?;
                let anchor =
                    classifier.record_lock.retirement_anchor.as_ref().ok_or("anchor absent")?;
                assert_eq!(
                    file_identity(&followed)?,
                    file_identity(anchor)?,
                    "following the replacement would falsely identify our object"
                );
                assert_ne!(
                    file_identity(&named)?,
                    file_identity(anchor)?,
                    "named reparse object must differ"
                );
                drop((followed, named));
            } else {
                std::fs::write(replaced, sentinel)?;
                let unreadable = OpenOptions::new().read(true).share_mode(0).open(replaced)?;
                assert_eq!(
                    classifier.confirm_retirement().unwrap_err().raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION as i32)
                );
                assert!(!classifier.retirement_confirmed());
                assert!(classifier.record_lock.retirement_anchor.is_some());
                assert!(if replace_staging {
                    classifier.record_lock.staging_pending
                } else {
                    classifier.record_lock.committed
                });
                drop(unreadable);
            }
            classifier.confirm_retirement()?;
            assert!(classifier.retirement_confirmed());
            assert!(classifier.record_lock.retirement_anchor.is_none());
            assert!(!other.try_exists()?);
            if reparse {
                assert!(
                    std::fs::symlink_metadata(replaced)?.file_type().is_symlink(),
                    "dangling foreign link must be retained"
                );
            } else {
                assert_eq!(std::fs::read(replaced)?, sentinel);
            }
            log.record(format!("replace_staging={replace_staging}; reparse={reparse}; foreign retained; owned alias retired"))?;
            drop(classifier);
            std::fs::remove_file(replaced)?;
        }
    }
    std::fs::remove_dir_all(&work)?;
    assert!(!work.try_exists()?);
    log.record("all exact fixture aliases retired or explicitly retained then reclaimed; no process allocated; work root absent")?;
    log.passed = true;
    Ok(())
}
