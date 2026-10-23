// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for M5: Resource Governance, Teardown Hardening, and Failure Recovery.
//!
//! Cross-platform unit tests and Windows-specific end-to-end tests for:
//! - CPU rate control configuration
//! - Job Object metrics
//! - Session registry
//! - Orphan cleanup
//! - Enhanced teardown

// ── Cross-platform unit tests ───────────────────────────────────────────────

#[cfg(windows)]
mod resource_unit_tests {
    use ah_sandbox_windows::job_object::{CpuRateLimit, JobMetrics, JobObjectConfig};
    use ah_sandbox_windows::session_registry::{SessionRecord, SessionRegistry};

    #[test]
    fn test_cpu_rate_config_hard_cap() {
        let config = JobObjectConfig {
            active_process_limit: 10,
            process_memory_limit: 1024 * 1024,
            cpu_rate: Some(CpuRateLimit::HardCap(50)),
            ..JobObjectConfig::default()
        };
        assert_eq!(config.cpu_rate, Some(CpuRateLimit::HardCap(50)));
    }

    #[test]
    fn test_cpu_rate_config_weight() {
        let config = JobObjectConfig {
            active_process_limit: 0,
            process_memory_limit: 0,
            cpu_rate: Some(CpuRateLimit::Weight(3)),
            ..JobObjectConfig::default()
        };
        assert_eq!(config.cpu_rate, Some(CpuRateLimit::Weight(3)));
    }

    #[test]
    fn test_cpu_rate_config_none() {
        let config = JobObjectConfig::default();
        assert_eq!(config.cpu_rate, None);
    }

    #[test]
    fn test_job_metrics_struct_defaults() {
        let metrics = JobMetrics::default();
        assert_eq!(metrics.active_processes, 0);
        assert_eq!(metrics.total_processes, 0);
        assert_eq!(metrics.total_user_time_100ns, 0);
        assert_eq!(metrics.total_kernel_time_100ns, 0);
        assert_eq!(metrics.read_operations, 0);
        assert_eq!(metrics.write_operations, 0);
        assert_eq!(metrics.read_bytes, 0);
        assert_eq!(metrics.write_bytes, 0);
        assert_eq!(metrics.peak_process_memory, 0);
        assert_eq!(metrics.peak_job_memory, 0);
    }

    #[test]
    fn test_session_registry_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("test-roundtrip.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        let record = SessionRecord {
            session_id: "rt-1".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: Some("ah-sandbox-rt-1".to_string()),
            ipc_pipe: r"\\.\pipe\ah-sandbox-rt-1".to_string(),
            created_at: "2025-06-01T12:00:00Z".to_string(),
            launcher_pid: 9999,
        };

        registry.register(record.clone()).unwrap_or_else(|_| panic!("register failed"));

        let sessions = registry.list().unwrap_or_else(|_| panic!("list failed"));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0], record);

        registry.deregister("rt-1").unwrap_or_else(|_| panic!("deregister failed"));

        let sessions = registry.list().unwrap_or_else(|_| panic!("list failed"));
        assert!(sessions.is_empty());
    }

    #[test]
    fn test_orphan_detection_dead_pid() {
        use ah_sandbox_windows::orphan_cleanup::cleanup_orphaned_sessions_with_registry;

        let dir = tempfile::TempDir::new().unwrap_or_else(|_| {
            panic!("failed to create temp dir");
        });
        let path = dir.path().join("orphan-detection.json");
        let registry = SessionRegistry::open_at(path).unwrap_or_else(|_| {
            panic!("failed to open registry");
        });

        // Register a session with a dead PID
        let record = SessionRecord {
            session_id: "dead-1".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: r"\\.\pipe\ah-sandbox-dead-1".to_string(),
            created_at: "2025-06-01T12:00:00Z".to_string(),
            launcher_pid: u32::MAX, // extremely unlikely to be a real PID
        };

        registry.register(record).unwrap_or_else(|_| panic!("register failed"));

        let result = cleanup_orphaned_sessions_with_registry(&registry)
            .unwrap_or_else(|_| panic!("cleanup failed"));

        assert_eq!(result.sessions_cleaned, 1);

        let remaining = registry.list().unwrap_or_else(|_| panic!("list failed"));
        assert!(remaining.is_empty());
    }

    #[test]
    fn test_cpu_rate_limit_equality() {
        assert_eq!(CpuRateLimit::HardCap(50), CpuRateLimit::HardCap(50));
        assert_ne!(CpuRateLimit::HardCap(50), CpuRateLimit::HardCap(75));
        assert_ne!(CpuRateLimit::HardCap(50), CpuRateLimit::Weight(5));
        assert_eq!(CpuRateLimit::Weight(3), CpuRateLimit::Weight(3));
    }
}

// ── Windows e2e tests ───────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod windows_resource_tests {
    use ah_sandbox_windows::job_object::{CpuRateLimit, JobObjectConfig, JobObjectContainer};
    use ah_sandbox_windows::session_registry::{SessionRecord, SessionRegistry};
    use ah_sandbox_windows_e2e_tests::find_helper_path;
    use ah_sandbox_windows_e2e_tests::inject;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    /// Test that CPU rate control with hard cap can be applied to a Job Object.
    #[test]
    fn e2e_windows_cpu_rate_limit_applied() {
        let config = JobObjectConfig {
            active_process_limit: 10,
            process_memory_limit: 0,
            cpu_rate: Some(CpuRateLimit::HardCap(50)),
            ..JobObjectConfig::default()
        };

        let job = JobObjectContainer::create("test-cpu-rate", &config)
            .expect("failed to create job object with CPU rate limit");

        // Launch a short-lived process to verify the job works
        let helper_path = find_helper_path();
        let helper_str = helper_path.to_string_lossy();
        let (process, thread, _pid) =
            inject::launch_plain(&helper_str, &["echo", "cpu-test"], CREATE_SUSPENDED)
                .expect("failed to launch process");

        unsafe { job.assign_process(process.raw()) }.expect("failed to assign process to job");

        unsafe { inject::resume_thread(thread.raw()) }.expect("failed to resume thread");

        let exit_code = unsafe { inject::wait_process(process.raw(), 10_000) }
            .expect("failed to wait for process");

        assert_eq!(
            exit_code, 0,
            "process should exit successfully with CPU rate limit applied"
        );
    }

    /// Test that CPU rate control with weight can be applied.
    #[test]
    fn e2e_windows_cpu_rate_weight_applied() {
        let config = JobObjectConfig {
            active_process_limit: 0,
            process_memory_limit: 0,
            cpu_rate: Some(CpuRateLimit::Weight(3)),
            ..JobObjectConfig::default()
        };

        let job = JobObjectContainer::create("test-cpu-weight", &config)
            .expect("failed to create job object with CPU weight");

        let helper_path = find_helper_path();
        let helper_str = helper_path.to_string_lossy();
        let (process, thread, _pid) =
            inject::launch_plain(&helper_str, &["echo", "weight-test"], CREATE_SUSPENDED)
                .expect("failed to launch process");

        unsafe { job.assign_process(process.raw()) }.expect("failed to assign process to job");

        unsafe { inject::resume_thread(thread.raw()) }.expect("failed to resume thread");

        let exit_code = unsafe { inject::wait_process(process.raw(), 10_000) }
            .expect("failed to wait for process");

        assert_eq!(
            exit_code, 0,
            "process should exit successfully with CPU weight applied"
        );
    }

    /// Test that Job Object metrics report non-zero values after running a process.
    #[test]
    fn e2e_windows_job_metrics_after_process() {
        let config = JobObjectConfig::default();
        let job = JobObjectContainer::create("test-metrics", &config)
            .expect("failed to create job object");

        let helper_path = find_helper_path();
        let helper_str = helper_path.to_string_lossy();
        // Use cpu-spin instead of echo so the process burns enough CPU time
        // to register on Windows performance counters (~15.6ms granularity).
        let (process, thread, _pid) =
            inject::launch_plain(&helper_str, &["cpu-spin", "1"], CREATE_SUSPENDED)
                .expect("failed to launch process");

        unsafe { job.assign_process(process.raw()) }.expect("failed to assign process to job");

        unsafe { inject::resume_thread(thread.raw()) }.expect("failed to resume thread");

        let _exit_code = unsafe { inject::wait_process(process.raw(), 10_000) }
            .expect("failed to wait for process");

        let metrics = job.query_metrics().expect("failed to query metrics");

        // After running a process, total_processes should be at least 1
        assert!(
            metrics.total_processes >= 1,
            "total_processes should be >= 1, got {}",
            metrics.total_processes
        );

        // CPU time should be non-zero (the process did some work)
        let total_cpu = metrics.total_user_time_100ns + metrics.total_kernel_time_100ns;
        assert!(
            total_cpu > 0,
            "total CPU time should be > 0, got user={}, kernel={}",
            metrics.total_user_time_100ns,
            metrics.total_kernel_time_100ns
        );
    }

    /// Test that Job Object metrics report I/O after a process does file I/O.
    #[test]
    fn e2e_windows_job_metrics_io_tracking() {
        let config = JobObjectConfig::default();
        let job = JobObjectContainer::create("test-io-metrics", &config)
            .expect("failed to create job object");

        let helper_path = find_helper_path();
        let helper_str = helper_path.to_string_lossy();

        // Use the write-file subcommand to generate I/O
        let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let test_file = temp_dir.path().join("io-test.txt");
        let test_file_str = test_file.to_string_lossy().to_string();

        let (process, thread, _pid) = inject::launch_plain(
            &helper_str,
            &["write-file", &test_file_str, "hello-io-test"],
            CREATE_SUSPENDED,
        )
        .expect("failed to launch process");

        unsafe { job.assign_process(process.raw()) }.expect("failed to assign process to job");

        unsafe { inject::resume_thread(thread.raw()) }.expect("failed to resume thread");

        let _exit_code = unsafe { inject::wait_process(process.raw(), 10_000) }
            .expect("failed to wait for process");

        let metrics = job.query_metrics().expect("failed to query metrics");

        // The process did at least one write operation
        assert!(
            metrics.write_operations > 0 || metrics.write_bytes > 0,
            "write metrics should be > 0 after file write: ops={}, bytes={}",
            metrics.write_operations,
            metrics.write_bytes
        );
    }

    /// Test orphan cleanup removes sessions with dead PIDs.
    #[test]
    fn e2e_windows_orphan_cleanup_after_launcher_crash() {
        use ah_sandbox_windows::orphan_cleanup::cleanup_orphaned_sessions_with_registry;

        let dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let path = dir.path().join("e2e-orphan.json");
        let registry = SessionRegistry::open_at(path).expect("failed to open registry");

        // Register a fake session with a definitely-dead PID
        let record = SessionRecord {
            session_id: "e2e-orphan-1".to_string(),
            sandbox_drive: "S:".to_string(),
            winfsp_drive: "Z:".to_string(),
            appcontainer_name: None,
            ipc_pipe: r"\\.\pipe\ah-sandbox-e2e-orphan-1".to_string(),
            created_at: "2025-06-01T12:00:00Z".to_string(),
            launcher_pid: u32::MAX,
        };

        registry.register(record).expect("register failed");

        let result = cleanup_orphaned_sessions_with_registry(&registry).expect("cleanup failed");

        assert_eq!(
            result.sessions_cleaned, 1,
            "should have cleaned up 1 orphaned session"
        );

        let remaining = registry.list().expect("list failed");
        assert!(
            remaining.is_empty(),
            "registry should be empty after cleanup"
        );
    }

    /// Test that the session registry persists across open/close cycles.
    #[test]
    fn e2e_windows_session_registry_persistence() {
        let dir = tempfile::TempDir::new().expect("failed to create temp dir");
        let path = dir.path().join("persist-test.json");

        // Write with first registry instance
        {
            let registry = SessionRegistry::open_at(path.clone()).expect("open failed");
            let record = SessionRecord {
                session_id: "persist-1".to_string(),
                sandbox_drive: "S:".to_string(),
                winfsp_drive: "Z:".to_string(),
                appcontainer_name: None,
                ipc_pipe: r"\\.\pipe\ah-sandbox-persist-1".to_string(),
                created_at: "2025-06-01T12:00:00Z".to_string(),
                launcher_pid: std::process::id(),
            };
            registry.register(record).expect("register failed");
        }

        // Read with second registry instance
        {
            let registry = SessionRegistry::open_at(path).expect("open failed");
            let sessions = registry.list().expect("list failed");
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0].session_id, "persist-1");
        }
    }
}
