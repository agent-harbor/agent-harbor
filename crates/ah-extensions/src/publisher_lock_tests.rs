// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real filesystem controls for the publisher lock. Deterministic interleaving
//! checks below prove the requested open modes, not reproduction of Darwin's
//! scheduler-dependent kernel defect on another OS.

#[cfg(unix)]
use ah_process_output::ReliableOutput;
#[path = "../tests/support/mod.rs"]
mod support;

use super::{open_publisher_lock_file, open_root, publisher_lock};
use cap_fs_ext::MetadataExt;
use std::fs;
use std::io::{Error, ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Barrier};

const LOCK: &str = ".publishers.lock";
const SENTINEL: &[u8] = b"existing lock contents must survive";

#[test]
fn publisher_lock_open_modes_split_competing_creation_without_truncation() {
    support::logged("publisher_lock_open_modes", |log| {
        let temporary = tempfile::tempdir()?;
        let root = open_root(temporary.path())?;
        let mut outcomes = Vec::new();
        let mut file = open_publisher_lock_file(|options| {
            // A competing creator wins after our real missing-file open but
            // before exclusive creation. The policy must then open, not create.
            if outcomes.len() == 1 {
                fs::write(temporary.path().join(LOCK), SENTINEL)?;
            }
            let result = root.open_with(LOCK, options);
            outcomes.push(result.as_ref().err().map(Error::kind));
            result
        })?;
        writeln!(log, "actual open outcomes: {outcomes:?}")?;
        assert_eq!(
            outcomes,
            [
                Some(ErrorKind::NotFound),
                Some(ErrorKind::AlreadyExists),
                None
            ]
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        assert_eq!(bytes, SENTINEL);
        assert_eq!(fs::read(temporary.path().join(LOCK))?, SENTINEL);

        // Steady state must use a single noncreating open. Reuse the actual
        // options on a missing probe to distinguish it from create-or-open.
        let mut calls = 0;
        let file = open_publisher_lock_file(|options| {
            calls += 1;
            let probe = root.open_with("missing-probe", options).unwrap_err();
            assert_eq!(probe.kind(), ErrorKind::NotFound);
            root.open_with(LOCK, options)
        })?;
        assert_eq!(calls, 1);
        assert_eq!(file.metadata()?.len(), SENTINEL.len() as u64);
        assert!(!temporary.path().join("missing-probe").exists());

        // Removing the competing winner before the final open is not ordinary
        // creation contention. A real missing entry must stay missing rather
        // than silently creating a second inode and splitting the lock domain.
        let removed = tempfile::tempdir()?;
        let removed_root = open_root(removed.path())?;
        let mut calls = 0;
        let error = open_publisher_lock_file(|options| {
            calls += 1;
            if calls == 2 {
                fs::write(removed.path().join(LOCK), SENTINEL)?;
            } else if calls == 3 {
                fs::remove_file(removed.path().join(LOCK))?;
            }
            removed_root.open_with(LOCK, options)
        })
        .unwrap_err();
        writeln!(
            log,
            "removed competing lock: calls={calls}; error={error:?}"
        )?;
        assert_eq!(calls, 3);
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(!removed.path().join(LOCK).exists());
        Ok(())
    });
}

#[test]
fn publisher_lock_open_errors_do_not_retry_or_coerce_noncontention_failures() {
    support::logged("publisher_lock_error_transitions", |log| {
        for kinds in [
            vec![ErrorKind::PermissionDenied],
            vec![ErrorKind::AlreadyExists],
            vec![ErrorKind::NotFound, ErrorKind::PermissionDenied],
            vec![ErrorKind::NotFound, ErrorKind::NotFound],
            vec![
                ErrorKind::NotFound,
                ErrorKind::AlreadyExists,
                ErrorKind::NotFound,
            ],
            vec![
                ErrorKind::NotFound,
                ErrorKind::AlreadyExists,
                ErrorKind::PermissionDenied,
            ],
        ] {
            let mut calls = 0;
            let error = open_publisher_lock_file(|_| {
                let kind = *kinds.get(calls).expect("unexpected retry after terminal error");
                calls += 1;
                Err(Error::new(kind, format!("precise failure at call {calls}")))
            })
            .unwrap_err();
            writeln!(log, "sequence={kinds:?}; calls={calls}; error={error:?}")?;
            assert_eq!(calls, kinds.len());
            assert_eq!(error.kind(), *kinds.last().unwrap());
            assert_eq!(
                error.to_string(),
                format!("precise failure at call {}", kinds.len())
            );
        }
        Ok(())
    });
}

#[test]
fn publisher_lock_concurrent_first_creation_serializes_held_file_updates() {
    support::logged("publisher_lock_concurrent_creation", |log| {
        const WORKERS: usize = 16;
        for round in 0..16 {
            let temporary = tempfile::tempdir()?;
            let root = Arc::new(open_root(temporary.path())?);
            let barrier = Arc::new(Barrier::new(WORKERS));
            let mut workers = Vec::new();
            for _ in 0..WORKERS {
                let root = root.clone();
                let barrier = barrier.clone();
                workers.push(std::thread::spawn(move || -> anyhow::Result<_> {
                    barrier.wait();
                    let mut file = cap_std::fs::File::from_std(publisher_lock(&root)?);
                    let mut previous = Vec::new();
                    file.read_to_end(&mut previous)?;
                    let value = if previous.is_empty() {
                        0
                    } else {
                        u64::from_le_bytes(previous.try_into().expect("complete locked counter"))
                    };
                    std::thread::yield_now();
                    file.seek(SeekFrom::Start(0))?;
                    file.write_all(&(value + 1).to_le_bytes())?;
                    let metadata = file.metadata()?;
                    Ok((value, metadata.dev(), metadata.ino()))
                }));
            }
            // Join everyone before inspecting failures; a failing assertion
            // must not abandon workers while their fixture is being removed.
            let outcomes: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
            let mut observations = Vec::new();
            for outcome in outcomes {
                let outcome = outcome.expect("publisher lock worker panicked");
                writeln!(log, "round={round}; outcome={outcome:?}")?;
                observations.push(outcome?);
            }
            observations.sort_unstable();
            assert_eq!(
                observations.iter().map(|entry| entry.0).collect::<Vec<_>>(),
                (0..WORKERS as u64).collect::<Vec<_>>()
            );
            let identity = (observations[0].1, observations[0].2);
            assert!(observations.iter().all(|entry| (entry.1, entry.2) == identity));
            assert_eq!(
                fs::read(temporary.path().join(LOCK))?,
                (WORKERS as u64).to_le_bytes()
            );
        }
        Ok(())
    });
}

#[test]
fn publisher_lock_preserves_contents_parent_identity_and_exclusive_handle() {
    support::logged("publisher_lock_held_identity", |log| {
        let temporary = tempfile::tempdir()?;
        let original = temporary.path().join("market");
        let moved = temporary.path().join("held-market");
        fs::create_dir(&original)?;
        fs::write(original.join(LOCK), SENTINEL)?;
        let root = open_root(&original)?;
        let expected = root.open(LOCK)?.metadata()?;
        #[cfg(unix)]
        let held_parent = {
            fs::rename(&original, &moved)?;
            fs::create_dir(&original)?;
            fs::write(original.join(LOCK), b"untrusted replacement parent")?;
            moved
        };
        #[cfg(windows)]
        let held_parent = {
            // cap-primitives deliberately opens directories without
            // FILE_SHARE_DELETE. Windows prevents the replacement outright.
            let error = fs::rename(&original, &moved).unwrap_err();
            writeln!(log, "held parent rename refused: {error:?}")?;
            assert_eq!(error.raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
            assert!(original.is_dir());
            assert!(!moved.exists());
            original.clone()
        };
        let mut held = cap_std::fs::File::from_std(publisher_lock(&root)?);
        let actual = held.metadata()?;
        assert_eq!(
            (actual.dev(), actual.ino()),
            (expected.dev(), expected.ino())
        );
        let mut bytes = Vec::new();
        held.read_to_end(&mut bytes)?;
        assert_eq!(bytes, SENTINEL);
        let independent =
            fs::OpenOptions::new().read(true).write(true).open(held_parent.join(LOCK))?;
        let error = fs2::FileExt::try_lock_exclusive(&independent).unwrap_err();
        writeln!(log, "independent lock refused while held: {error:?}")?;
        assert_eq!(
            error.raw_os_error(),
            fs2::lock_contended_error().raw_os_error()
        );
        drop(held);
        // Independent positive control: this exact file becomes lockable on
        // release, ruling out a permanently invalid probe descriptor.
        fs2::FileExt::try_lock_exclusive(&independent)?;
        fs2::FileExt::unlock(&independent)?;
        assert_eq!(fs::read(held_parent.join(LOCK))?, SENTINEL);
        #[cfg(unix)]
        assert_eq!(
            fs::read(original.join(LOCK))?,
            b"untrusted replacement parent"
        );
        Ok(())
    });
}

#[test]
fn publisher_lock_refuses_hard_links_and_directory_without_changing_contents() {
    support::logged("publisher_lock_nonregular", |log| {
        let temporary = tempfile::tempdir()?;
        let root = open_root(temporary.path())?;
        let outside = temporary.path().join("outside");
        fs::write(&outside, SENTINEL)?;
        fs::hard_link(&outside, temporary.path().join(LOCK))?;
        let error = publisher_lock(&root).unwrap_err();
        writeln!(log, "hard link refused: {error:#}")?;
        assert!(error.to_string().contains("hard-linked payload file is forbidden"));
        assert_eq!(fs::read(&outside)?, SENTINEL);
        fs::remove_file(temporary.path().join(LOCK))?;
        fs::create_dir(temporary.path().join(LOCK))?;
        let error = publisher_lock(&root).unwrap_err();
        writeln!(log, "directory refused: {error:#}")?;
        assert_eq!(
            error.to_string(),
            "open publisher registration lock .publishers.lock"
        );
        assert!(error.downcast_ref::<Error>().is_some());
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn publisher_lock_nofollow_rejects_symlinks_at_every_open_phase() {
    support::logged("publisher_lock_symlink_phases", |log| {
        for phase in 1..=3 {
            for target_exists in [false, true] {
                let temporary = tempfile::tempdir()?;
                let root = open_root(temporary.path())?;
                let target = temporary.path().join("target");
                if target_exists {
                    fs::write(&target, SENTINEL)?;
                }
                let mut calls = 0;
                let error = open_publisher_lock_file(|options| {
                    calls += 1;
                    if phase == 3 && calls == 2 {
                        fs::write(temporary.path().join(LOCK), b"competing creator")?;
                    }
                    if calls == phase {
                        if phase == 3 {
                            fs::remove_file(temporary.path().join(LOCK))?;
                        }
                        std::os::unix::fs::symlink("target", temporary.path().join(LOCK))?;
                    }
                    root.open_with(LOCK, options)
                })
                .unwrap_err();
                writeln!(
                    log,
                    "phase={phase}; target_exists={target_exists}; calls={calls}; error={error:?}"
                )?;
                assert!(calls <= 3);
                assert!(root.symlink_metadata(LOCK)?.file_type().is_symlink());
                if target_exists {
                    assert_eq!(fs::read(&target)?, SENTINEL);
                } else {
                    assert!(!target.exists());
                }
            }
        }
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn publisher_lock_unix_fifo_is_rejected_without_blocking() {
    const CHILD: &str = "AH_EXTRAS_PUBLISHER_FIFO_CHILD";
    if let Some(path) = std::env::var_os(CHILD) {
        support::logged("publisher_lock_fifo_child", |log| {
            let root = open_root(std::path::Path::new(&path))?;
            let error = publisher_lock(&root).unwrap_err();
            writeln!(log, "FIFO refused: {error:#}")?;
            assert!(error.to_string().contains("special file or wrong payload kind"));
            fs::write(
                std::path::Path::new(&path).join("fifo-checked"),
                b"rejected",
            )?;
            Ok(())
        });
        return;
    }
    support::logged("publisher_lock_fifo_bounded", |log| {
        let temporary = tempfile::tempdir()?;
        let output = std::process::Command::new("mkfifo")
            .arg(temporary.path().join(LOCK))
            .reliable_output()?;
        log.write_all(&output.stdout)?;
        log.write_all(&output.stderr)?;
        assert!(output.status.success(), "real FIFO fixture creation failed");
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "payload::publisher_lock_tests::publisher_lock_unix_fifo_is_rejected_without_blocking", "--nocapture"])
            .env(CHILD, temporary.path())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                panic!("publisher lock FIFO open exceeded the bounded child deadline");
            }
            // Polling only bounds a broken opener; no test interleaving or
            // correctness assertion depends on this interval.
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        writeln!(log, "FIFO child status: {status}")?;
        assert!(status.success());
        assert_eq!(
            fs::read(temporary.path().join("fifo-checked"))?,
            b"rejected"
        );
        Ok(())
    });
}
