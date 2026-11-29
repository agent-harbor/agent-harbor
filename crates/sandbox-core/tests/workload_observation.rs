// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real PID-namespace teardown and its private helper pipe, without a daemon or
//! cgroup service. No mocks: the production setup helper and command supervisor
//! run a shell whose detached job survives until retirement. The CLI's separate
//! default-sandbox test additionally covers delegated cgroups and IPC mounts.
#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use sandbox_core::process::workload_observation::WorkloadObservation;
use sandbox_core::{NamespaceConfig, ProcessConfig, ProcessManager};
use std::io::Write as _;
use std::sync::{Arc, Mutex};

struct FailureLog(std::path::PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.0.display(),
                size
            );
        }
    }
}

#[test]
fn namespace_teardown_reports_jobs_and_protects_its_observation_pipe() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    for missing in [false, true] {
        let log_dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report/r5");
        std::fs::create_dir_all(&log_dir).unwrap();
        let log = tempfile::Builder::new()
            .prefix("namespace-observation-")
            .suffix(".log")
            .tempfile_in(&log_dir)
            .unwrap()
            .into_temp_path()
            .keep()
            .unwrap();
        let _failure_log = FailureLog(log.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        let received = events.clone();
        let command = if missing {
            vec!["/no-such-r5-agent".into()]
        } else {
            vec!["sh".into(), "-c".into(),
                "if ls /proc/$PPID/fd >/dev/null 2>&1; then exit 88; fi; setsid sh -c 'trap \"\" HUP TERM; exec sleep 300' </dev/null >/dev/null 2>&1 & sleep 0.2; exit 0".into()]
        };
        let result = ProcessManager::with_config(ProcessConfig {
            command,
            working_dir: Some("/".into()),
            env: vec![("R5_SESSION".into(), "namespace-test".into())],
            ..Default::default()
        })
        .with_namespace_config(NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: false,
            ipc_ns: false,
            net_ns: true,
            time_ns: false,
            uid_map: None,
            gid_map: None,
        })
        .with_workload_observer(
            ("R5_SESSION".into(), "namespace-test".into()),
            Arc::new(move |event| received.lock().unwrap().push(event)),
        )
        .exec_as_pid1_status();
        let events = events.lock().unwrap();
        std::fs::write(&log, format!("result={result:?}\nevents={events:?}\n")).unwrap();
        let status = result.unwrap_or_else(|error| panic!("{error}; log={}", log.display()));
        assert_eq!(
            status.code(),
            Some(if missing { 127 } else { 0 }),
            "{}",
            log.display()
        );
        if missing {
            assert!(
                matches!(events.as_slice(), [WorkloadObservation::NotStarted]),
                "{events:?}; {}",
                log.display()
            );
        } else {
            assert!(
                matches!(events.first(), Some(WorkloadObservation::Started)),
                "{events:?}"
            );
            assert!(events.iter().any(|event| matches!(event, WorkloadObservation::Survivor { name, .. } if name == "sleep")), "{events:?}; {}", log.display());
            assert!(
                matches!(events.last(), Some(WorkloadObservation::ObservedExit)),
                "{events:?}"
            );
        }
    }
}
