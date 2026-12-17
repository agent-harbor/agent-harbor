// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AH Filesystem Snapshots Daemon
//
// This crate implements a privileged daemon for handling filesystem snapshot operations
// with proper privilege escalation using sudo.

#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod containment;
#[cfg(unix)]
mod elevation;
#[cfg(unix)]
pub mod fuse_manager;
#[cfg(unix)]
mod helper_bin;
#[cfg(unix)]
pub mod interpose_manager;
#[cfg(unix)]
pub mod operations;
#[cfg(unix)]
pub mod replacement;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
mod supervisor_process;
pub mod types;

#[cfg(all(test, unix))]
mod tests {
    use crate::server::DaemonState;
    use crate::types::{Request, Response};
    use ssz::{Decode, Encode};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_protocol_test_log(test_name: &str, body: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-test-daemon-protocol-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, body).expect("write protocol test log");
        path
    }

    /// Verifies that Request can be SSZ-encoded and decoded without data loss.
    #[test]
    fn test_ssz_encoding_roundtrip() {
        let request = Request::ping();
        let encoded = request.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&encoded).unwrap();
        assert_eq!(request, decoded);
    }

    /// Test SSZ encoding roundtrip for SetMountpointZfs request.
    /// Verifies that the new ZFS mountpoint operation serializes and deserializes correctly.
    #[test]
    fn test_ssz_encoding_roundtrip_set_mountpoint_zfs() {
        let request =
            Request::set_mountpoint_zfs("testpool/dataset".to_string(), "/mnt/test".to_string());
        let encoded = request.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&encoded).unwrap();
        assert_eq!(request, decoded);
    }

    /// Test SSZ encoding roundtrip for UnmountZfs request.
    /// Verifies that the new ZFS unmount operation serializes and deserializes correctly.
    #[test]
    fn test_ssz_encoding_roundtrip_unmount_zfs() {
        let request = Request::unmount_zfs("testpool/dataset".to_string());
        let encoded = request.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&encoded).unwrap();
        assert_eq!(request, decoded);
    }

    /// Test SSZ encoding roundtrip for the non-mutating ZFS policy validation request.
    #[test]
    fn test_ssz_encoding_roundtrip_validate_zfs_dataset() {
        let request = Request::validate_zfs_dataset("testpool/dataset".to_string());
        let encoded = request.as_ssz_bytes();
        let decoded = Request::from_ssz_bytes(&encoded).unwrap();
        assert_eq!(request, decoded);
    }

    /// Test that SetMountpointZfs request constructor properly encodes dataset and mountpoint.
    #[test]
    fn test_set_mountpoint_zfs_request_creation() {
        let dataset = "AH_test_zfs/workspace".to_string();
        let mountpoint = "/home/user/.agent-harbor/snapshots/ws1".to_string();
        let request = Request::set_mountpoint_zfs(dataset.clone(), mountpoint.clone());

        match request {
            Request::SetMountpointZfs((ds_bytes, mp_bytes)) => {
                assert_eq!(ds_bytes, dataset.into_bytes());
                assert_eq!(mp_bytes, mountpoint.into_bytes());
            }
            _ => panic!("Expected SetMountpointZfs request variant"),
        }
    }

    /// Test that UnmountZfs request constructor properly encodes the dataset name.
    #[test]
    fn test_unmount_zfs_request_creation() {
        let dataset = "AH_test_zfs/workspace".to_string();
        let request = Request::unmount_zfs(dataset.clone());

        match request {
            Request::UnmountZfs(ds_bytes) => {
                assert_eq!(ds_bytes, dataset.into_bytes());
            }
            _ => panic!("Expected UnmountZfs request variant"),
        }
    }

    /// Test that ValidateZfsDataset request constructor properly encodes the dataset name.
    #[test]
    fn test_validate_zfs_dataset_request_creation() {
        let dataset = "AH_test_zfs/workspace".to_string();
        let request = Request::validate_zfs_dataset(dataset.clone());

        match request {
            Request::ValidateZfsDataset(ds_bytes) => {
                assert_eq!(ds_bytes, dataset.into_bytes());
            }
            _ => panic!("Expected ValidateZfsDataset request variant"),
        }
    }

    /// Test that the owned-ZFS protocol probe encodes the dataset name.
    #[test]
    fn test_validate_zfs_owned_protocol_request_creation() {
        let dataset = "AH_test_zfs/workspace".to_string();
        let request = Request::validate_zfs_owned_protocol(dataset.clone());

        match request {
            Request::ValidateZfsOwnedProtocol(ds_bytes) => {
                assert_eq!(ds_bytes, dataset.into_bytes());
            }
            _ => panic!("Expected ValidateZfsOwnedProtocol request variant"),
        }
    }

    /// Test that the owned-create protocol probe encodes the parent dataset.
    #[test]
    fn test_validate_zfs_owned_create_protocol_request_creation() {
        let _log_path = write_protocol_test_log(
            "validate-owned-zfs-create-protocol-construction",
            "verifies the selector-31 capability probe preserves its parent dataset\n",
        );
        let dataset = "AH_test_zfs/workspace".to_string();
        let request = Request::validate_zfs_owned_create_protocol(dataset.clone());

        match request {
            Request::ValidateZfsOwnedCreateProtocol(ds_bytes) => {
                assert_eq!(ds_bytes, dataset.into_bytes());
            }
            _ => panic!("Expected ValidateZfsOwnedCreateProtocol request variant"),
        }
    }

    /// `ResolveUserRoot` round-trips, and the daemon refuses it, before
    /// touching the filesystem, for a peer without credentials and for a
    /// non-root peer naming another uid.
    #[test]
    fn resolve_user_root_roundtrips_and_refuses_unverified_or_foreign_peers() {
        use crate::server::{ActiveSessions, PeerCred};

        let log_path = write_protocol_test_log(
            "resolve-user-root-refusals",
            "verifies ResolveUserRoot SSZ round-trip and its identity refusals\n",
        );
        let request = Request::resolve_user_root(4242, 4242);
        let decoded = Request::from_ssz_bytes(&request.as_ssz_bytes()).unwrap();
        assert_eq!(request, decoded);
        assert_eq!(request.kind(), "ResolveUserRoot");

        let state = DaemonState::default();
        // SAFETY: geteuid and getegid have no preconditions and cannot fail.
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let foreign_uid = if euid == 4242 { 4243 } else { 4242 };
        for (what, request, peer) in [
            (
                "a peer without credentials",
                Request::resolve_user_root(euid, egid),
                None,
            ),
            (
                "a non-root peer naming another uid",
                Request::resolve_user_root(foreign_uid, egid),
                Some(PeerCred::new(if euid == 0 { 1 } else { euid }, egid)),
            ),
        ] {
            let response = tokio_test::block_on(state.process_request(
                request,
                "test-session".to_string(),
                Vec::new(),
                ActiveSessions::new(),
                peer,
            ));
            match response {
                Response::Error(message) => {
                    let message = String::from_utf8_lossy(&message);
                    assert!(
                        message.contains("ResolveUserRoot refused"),
                        "{what}: unexpected refusal {message}; log={}",
                        log_path.display()
                    );
                }
                other => panic!(
                    "{what}: ResolveUserRoot must be refused, got {other:?}; log={}",
                    log_path.display()
                ),
            }
        }
    }

    #[test]
    fn test_ping_response() {
        use crate::server::ActiveSessions;

        let request = Request::ping();
        let state = DaemonState::default();
        let active_sessions = ActiveSessions::new();
        let response = tokio_test::block_on(state.process_request(
            request,
            "test-session".to_string(),
            Vec::new(),
            active_sessions,
            None,
        ));
        match response {
            Response::Success(_) => {} // Expected
            _ => panic!("Expected Success response"),
        }
    }

    /// Verifies that the non-mutating ZFS validation request uses the daemon
    /// allowlist policy without shelling out to ZFS.
    #[test]
    fn test_validate_zfs_dataset_request_uses_allowlist() {
        use crate::server::ActiveSessions;

        let _log_path = write_protocol_test_log(
            "validate-zfs-dataset-allowlist",
            "verifies ValidateZfsDataset returns success/error from daemon policy\n",
        );
        let state = DaemonState::new_with_options(
            "info".to_string(),
            false,
            std::env::temp_dir(),
            vec!["pool/allowed".to_string()],
            vec![],
            false,
        );

        let allowed = tokio_test::block_on(state.process_request(
            Request::validate_zfs_dataset("pool/allowed/work".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        assert!(
            matches!(allowed, Response::Success(_)),
            "allowed dataset should validate successfully: {allowed:?}"
        );

        let denied = tokio_test::block_on(state.process_request(
            Request::validate_zfs_dataset("rpool/userdata/home".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        match denied {
            Response::Error(message) => {
                let message = String::from_utf8_lossy(&message);
                assert!(
                    message.contains("Dataset restriction"),
                    "denial should include the allowlist reason: {message}"
                );
            }
            other => panic!("disallowed dataset should return an error, got {other:?}"),
        }
    }

    /// The owned-ZFS capability probe must remain non-mutating while applying
    /// the same dataset policy as the mutation selectors it advertises.
    #[test]
    fn test_validate_zfs_owned_protocol_request_uses_allowlist() {
        use crate::server::ActiveSessions;

        let _log_path = write_protocol_test_log(
            "validate-owned-zfs-protocol-allowlist",
            "verifies the owned-ZFS capability probe applies daemon policy\n",
        );
        let state = DaemonState::new_with_options(
            "info".to_string(),
            false,
            std::env::temp_dir(),
            vec!["pool/allowed".to_string()],
            vec![],
            false,
        );

        let allowed = tokio_test::block_on(state.process_request(
            Request::validate_zfs_owned_protocol("pool/allowed/work".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        assert!(
            matches!(allowed, Response::Success(_)),
            "allowed dataset should advertise owned-ZFS support: {allowed:?}"
        );
        let create_allowed = tokio_test::block_on(state.process_request(
            Request::validate_zfs_owned_create_protocol("pool/allowed/work".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        assert!(
            matches!(create_allowed, Response::Success(_)),
            "allowed dataset should advertise owned-create support: {create_allowed:?}"
        );

        let denied = tokio_test::block_on(state.process_request(
            Request::validate_zfs_owned_protocol("rpool/userdata/home".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        assert!(
            matches!(denied, Response::Error(_)),
            "disallowed dataset must not advertise owned-ZFS support: {denied:?}"
        );
        let create_denied = tokio_test::block_on(state.process_request(
            Request::validate_zfs_owned_create_protocol("rpool/userdata/home".to_string()),
            "test-session".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            None,
        ));
        assert!(
            matches!(create_denied, Response::Error(_)),
            "disallowed dataset must not advertise owned-create support: {create_denied:?}"
        );
    }

    /// Verifies that ZFS clone requests contain correct snapshot and clone names.
    #[test]
    fn test_zfs_clone_request_creation() {
        let request = Request::clone_zfs("test_snapshot".to_string(), "test_clone".to_string());
        match request {
            Request::CloneZfs((snap, clone)) => {
                assert_eq!(String::from_utf8_lossy(&snap), "test_snapshot");
                assert_eq!(String::from_utf8_lossy(&clone), "test_clone");
            }
            _ => panic!("Expected CloneZfs variant"),
        }
    }

    /// Verifies that Response constructors create correct Success and Error variants.
    #[test]
    fn test_response_constructors() {
        let success_resp = Response::success();
        match success_resp {
            Response::Success(_) => {} // Expected
            _ => panic!("Expected Success response"),
        }

        let error_resp = Response::error("test error".to_string());
        match error_resp {
            Response::Error(msg) => {
                assert_eq!(String::from_utf8_lossy(&msg), "test error");
            }
            _ => panic!("Expected Error response"),
        }
    }

    /// Verifies ZFS dataset and snapshot existence checks work correctly.
    #[test]
    fn test_zfs_dataset_validation() {
        use crate::operations::{zfs_dataset_exists, zfs_snapshot_exists};

        // Check if ZFS is available by trying to list pools
        let zfs_available = tokio_test::block_on(async {
            crate::supervisor_process::daemon_command("zfs")
                .arg("list")
                .arg("-H")
                .arg("-o")
                .arg("name")
                .output()
                .await
                .is_ok()
        });

        if !zfs_available {
            tracing::warn!("ZFS not available, skipping test");
            return;
        }

        // Check if the test dataset exists
        let test_dataset = "AH_test_zfs/test_dataset";
        let test_dataset_exists = tokio_test::block_on(zfs_dataset_exists(test_dataset));

        if !test_dataset_exists {
            tracing::warn!(dataset = %test_dataset, "ZFS test dataset does not exist, skipping test");
            return;
        }

        // Test with known ZFS pool/dataset
        assert!(test_dataset_exists, "ZFS test dataset should exist");

        // Test with non-existent dataset
        let nonexistent_exists =
            tokio_test::block_on(zfs_dataset_exists("AH_test_zfs/nonexistent"));
        assert!(
            !nonexistent_exists,
            "Non-existent ZFS dataset should not exist"
        );

        // Test with invalid snapshot
        let invalid_snapshot = tokio_test::block_on(zfs_snapshot_exists(&format!(
            "{}@nonexistent",
            test_dataset
        )));
        assert!(
            !invalid_snapshot,
            "Non-existent ZFS snapshot should not exist"
        );
    }

    /// Verifies that non-existent paths are not reported as Btrfs subvolumes.
    #[test]
    fn test_btrfs_subvolume_validation() {
        use crate::operations::btrfs_subvolume_exists;

        // Test with non-existent path (should return false gracefully)
        let nonexistent = tokio_test::block_on(btrfs_subvolume_exists("/nonexistent/path"));
        assert!(
            !nonexistent,
            "Non-existent path should not be considered a Btrfs subvolume"
        );
    }

    /// The daemon-observed cost of a request: one `duration_ms` line at `debug`
    /// per request, for a request it services and for one it refuses.
    #[test]
    fn processed_requests_report_their_duration_at_debug() {
        use crate::operations::cost_log_capture::{capture_at, capture_debug, completions};
        use crate::server::ActiveSessions;
        use tracing::Level;

        let state = DaemonState::default();
        let (serviced, serviced_events) = capture_debug(|| {
            tokio_test::block_on(state.process_request(
                Request::ping(),
                "test-session".to_string(),
                Vec::new(),
                ActiveSessions::new(),
                None,
            ))
        });
        let (refused, refused_events) = capture_debug(|| {
            tokio_test::block_on(state.process_request(
                Request::snapshot_zfs("pool/work".to_string(), "pool/work@snap".to_string()),
                "test-session".to_string(),
                Vec::new(),
                ActiveSessions::new(),
                None,
            ))
        });
        let (_quiet, quiet_events) = capture_at(Level::INFO, || {
            tokio_test::block_on(state.process_request(
                Request::ping(),
                "test-session".to_string(),
                Vec::new(),
                ActiveSessions::new(),
                None,
            ))
        });
        let log = write_protocol_test_log(
            "processed-requests-report-their-duration",
            &format!(
                "serviced={serviced:?}\nserviced_events={serviced_events:#?}\n\
                 refused={refused:?}\nrefused_events={refused_events:#?}\n\
                 quiet_events={quiet_events:#?}\n"
            ),
        );

        assert!(
            matches!(serviced, Response::Success(_)),
            "timing must not change the response; log={}",
            log.display()
        );
        assert!(
            matches!(refused, Response::Error(_)),
            "the legacy selector must still be refused; log={}",
            log.display()
        );

        let serviced_line = completions(&serviced_events, "process_request");
        assert_eq!(serviced_line.len(), 1, "log={}", log.display());
        assert_eq!(
            serviced_line[0].level,
            Level::DEBUG,
            "log={}",
            log.display()
        );
        assert_eq!(
            serviced_line[0].field("request"),
            Some("Ping"),
            "log={}",
            log.display()
        );
        assert_eq!(
            serviced_line[0].field("outcome"),
            Some("ok"),
            "log={}",
            log.display()
        );
        assert!(
            serviced_line[0].duration_ms() < 60_000,
            "log={}",
            log.display()
        );

        let refused_line = completions(&refused_events, "process_request");
        assert_eq!(refused_line.len(), 1, "log={}", log.display());
        assert_eq!(
            refused_line[0].field("request"),
            Some("SnapshotZfs"),
            "log={}",
            log.display()
        );
        assert_eq!(
            refused_line[0].field("outcome"),
            Some("error"),
            "a refused request must be reported with its duration too; log={}",
            log.display()
        );
        refused_line[0].duration_ms();

        assert!(
            completions(&quiet_events, "process_request").is_empty(),
            "the duration line is a debug diagnostic, not an info event; log={}",
            log.display()
        );
    }
}

#[cfg(all(test, unix))]
mod integration_tests {
    use crate::types::{Request, Response};
    use ssz::{Decode, Encode};
    use tokio::io::AsyncWriteExt;

    const DAEMON_SOCKET_PATH: &str = "/tmp/agent-harbor/ah-fs-snapshots-daemon";

    /// Check if the daemon socket exists
    fn daemon_socket_exists() -> bool {
        std::path::Path::new(DAEMON_SOCKET_PATH).exists()
    }

    /// Ping the daemon to check if it's responsive
    async fn ping_daemon() -> bool {
        if !daemon_socket_exists() {
            return false;
        }

        // Try to connect and send a ping request
        match tokio::net::UnixStream::connect(DAEMON_SOCKET_PATH).await {
            Ok(mut stream) => {
                use tokio::io::AsyncReadExt;

                // Create ping request — length-prefixed binary SSZ.
                let ping_request = Request::ping();
                let request_bytes = ping_request.as_ssz_bytes();
                let len_bytes = (request_bytes.len() as u32).to_be_bytes();

                // Send request: [4-byte BE length][SSZ bytes]
                if stream.write_all(&len_bytes).await.is_err()
                    || stream.write_all(&request_bytes).await.is_err()
                {
                    return false;
                }

                // Read response: [4-byte BE length][SSZ bytes]
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).await.is_err() {
                    return false;
                }
                let resp_len = u32::from_be_bytes(len_buf) as usize;
                let mut resp_bytes = vec![0u8; resp_len];
                if stream.read_exact(&mut resp_bytes).await.is_err() {
                    return false;
                }
                if let Ok(response) = Response::from_ssz_bytes(&resp_bytes) {
                    matches!(response, Response::Success(_))
                } else {
                    false
                }
            }
            Err(_) => false,
        }
    }

    /// Send a request to the daemon and get response
    async fn send_daemon_request(request: Request) -> Result<Response, Box<dyn std::error::Error>> {
        use tokio::io::AsyncReadExt;

        let mut stream = tokio::net::UnixStream::connect(DAEMON_SOCKET_PATH).await?;
        let request_bytes = request.as_ssz_bytes();
        let len_bytes = (request_bytes.len() as u32).to_be_bytes();

        // Send request: [4-byte BE length][SSZ bytes]
        stream.write_all(&len_bytes).await?;
        stream.write_all(&request_bytes).await?;

        // Read response: [4-byte BE length][SSZ bytes]
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).await?;
        let resp_len = u32::from_be_bytes(len_buf) as usize;
        let mut response_bytes = vec![0u8; resp_len];
        stream.read_exact(&mut response_bytes).await?;

        let response = Response::from_ssz_bytes(&response_bytes).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("SSZ decode error: {:?}", e),
            )
        })?;

        Ok(response)
    }

    /// Verifies that daemon socket exists and responds to ping requests.
    #[tokio::test]
    async fn test_daemon_liveness() {
        if !daemon_socket_exists() {
            tracing::warn!(socket=%DAEMON_SOCKET_PATH, "Daemon socket not found");
            tracing::info!(
                "To run integration tests, start the daemon first: just start-ah-fs-snapshots-daemon"
            );
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Daemon not responsive (socket exists but ping failed)");
            tracing::info!("Ensure daemon running: just start-ah-fs-snapshots-daemon");
            return;
        }

        tracing::info!("Daemon is alive and responsive");
    }

    /// Verifies that daemon returns Success response for socket-based ping.
    #[tokio::test]
    async fn test_daemon_ping_via_socket() {
        if !daemon_socket_exists() {
            tracing::warn!("Skipping ping test - daemon socket not found");
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Skipping ping test - daemon not responsive");
            return;
        }

        // Test ping request/response
        match send_daemon_request(Request::ping()).await {
            Ok(response) => {
                assert!(
                    matches!(response, Response::Success(_)),
                    "Expected Success response, got {:?}",
                    response
                );
                tracing::info!("Ping test passed - daemon responds correctly to ping requests");
            }
            Err(e) => {
                panic!("Failed to send ping request: {}", e);
            }
        }
    }

    /// Tests ZFS snapshot creation via daemon socket communication.
    #[tokio::test]
    async fn test_daemon_zfs_operations() {
        if !daemon_socket_exists() {
            tracing::warn!("Skipping ZFS operations test - daemon socket not found");
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Skipping ZFS operations test - daemon not responsive");
            return;
        }

        // Check if ZFS test dataset exists by attempting a snapshot operation
        let test_dataset = "AH_test_zfs/test_dataset";
        match send_daemon_request(Request::snapshot_zfs(
            test_dataset.to_string(),
            format!("{}@integration_test_{}", test_dataset, std::process::id()),
        ))
        .await
        {
            Ok(response) => match response {
                Response::Success(_) => {
                    tracing::info!("ZFS snapshot creation test passed");
                }
                Response::Error(msg) => {
                    let error_msg = String::from_utf8_lossy(&msg);
                    tracing::warn!(error=%error_msg, "ZFS snapshot test failed");
                    tracing::info!(
                        "Ensure ZFS test filesystem is set up: just create-test-filesystems"
                    );
                }
                _ => {
                    tracing::warn!(?response, "Unexpected response for ZFS snapshot");
                }
            },
            Err(e) => {
                tracing::error!(error=%e, "Failed to send ZFS snapshot request");
            }
        }
    }

    /// Tests Btrfs snapshot creation via daemon socket communication.
    #[tokio::test]
    async fn test_daemon_btrfs_operations() {
        if !daemon_socket_exists() {
            tracing::warn!("Skipping Btrfs operations test - daemon socket not found");
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Skipping Btrfs operations test - daemon not responsive");
            return;
        }

        // For now, Btrfs testing is optional and will likely fail without proper setup
        // This is a placeholder for future comprehensive Btrfs testing
        match send_daemon_request(Request::snapshot_btrfs(
            "/tmp/test_source".to_string(),
            "/tmp/test_snapshot".to_string(),
        ))
        .await
        {
            Ok(response) => match response {
                Response::Error(msg) => {
                    let error_msg = String::from_utf8_lossy(&msg);
                    tracing::info!(error=%error_msg, "Btrfs snapshot test (expected failure without setup)");
                }
                _ => {
                    tracing::info!("Btrfs snapshot creation test passed (unexpected!)");
                }
            },
            Err(e) => {
                tracing::error!(error=%e, "Failed to send Btrfs snapshot request");
            }
        }
    }

    /// Verifies SSZ encoding roundtrip and daemon protocol for all request types.
    #[tokio::test]
    async fn test_daemon_communication_protocol() {
        if !daemon_socket_exists() {
            tracing::warn!("Skipping protocol test - daemon socket not found");
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Skipping protocol test - daemon not responsive");
            return;
        }

        // Test SSZ encoding/decoding roundtrip (unit test part)
        let requests = vec![
            Request::ping(),
            Request::snapshot_zfs("test_source".to_string(), "test_snapshot".to_string()),
            Request::clone_zfs("test_snapshot".to_string(), "test_clone".to_string()),
            Request::delete_zfs("test_target".to_string()),
            Request::snapshot_btrfs("test_source".to_string(), "test_snapshot".to_string()),
            Request::clone_btrfs("test_snapshot".to_string(), "test_clone".to_string()),
            Request::delete_btrfs("test_target".to_string()),
            // Test new ZFS mountpoint operations
            Request::set_mountpoint_zfs("test_dataset".to_string(), "/mnt/test".to_string()),
            Request::unmount_zfs("test_dataset".to_string()),
            Request::validate_zfs_dataset("test_dataset".to_string()),
        ];

        for request in requests {
            let encoded = request.as_ssz_bytes();
            let decoded = Request::from_ssz_bytes(&encoded).unwrap();
            assert_eq!(request, decoded);
        }

        // Test actual daemon communication
        let test_requests = vec![
            Request::ping(),
            Request::delete_zfs("nonexistent_dataset".to_string()), // Should fail gracefully
            Request::delete_btrfs("nonexistent_path".to_string()),  // Should fail gracefully
        ];

        for request in test_requests {
            match send_daemon_request(request.clone()).await {
                Ok(_response) => {
                    // Any response is fine - we just want to ensure the protocol works
                    tracing::info!(?request, "Protocol test passed");
                }
                Err(e) => {
                    tracing::error!(?request, error=%e, "Protocol test failed");
                }
            }
        }
    }

    /// Integration test for ZFS set mountpoint and unmount operations via daemon.
    /// These operations handle legacy mountpoint cases where ZFS clones inherit
    /// `mountpoint=legacy` from parent datasets.
    ///
    /// Note: This test requires:
    /// 1. A running daemon: `just start-ah-fs-snapshots-daemon`
    /// 2. ZFS test dataset: `just create-test-filesystems`
    #[tokio::test]
    async fn test_daemon_zfs_mountpoint_operations() {
        if !daemon_socket_exists() {
            tracing::warn!("Skipping ZFS mountpoint test - daemon socket not found");
            return;
        }

        if !ping_daemon().await {
            tracing::warn!("Skipping ZFS mountpoint test - daemon not responsive");
            return;
        }

        // Test SetMountpointZfs with a non-existent dataset (should fail gracefully)
        match send_daemon_request(Request::set_mountpoint_zfs(
            "nonexistent_dataset_for_test".to_string(),
            "/tmp/nonexistent_mountpoint".to_string(),
        ))
        .await
        {
            Ok(response) => match response {
                Response::Error(msg) => {
                    let error_msg = String::from_utf8_lossy(&msg);
                    // Expected: operation should fail for non-existent dataset
                    tracing::info!(
                        error = %error_msg,
                        "SetMountpointZfs test passed - non-existent dataset rejected as expected"
                    );
                }
                Response::Success(_) => {
                    tracing::warn!(
                        "SetMountpointZfs unexpectedly succeeded for non-existent dataset"
                    );
                }
                _ => {
                    tracing::warn!(?response, "Unexpected response for SetMountpointZfs");
                }
            },
            Err(e) => {
                tracing::error!(error = %e, "Failed to send SetMountpointZfs request");
            }
        }

        // Test UnmountZfs with a non-existent dataset (should fail gracefully)
        match send_daemon_request(Request::unmount_zfs(
            "nonexistent_dataset_for_test".to_string(),
        ))
        .await
        {
            Ok(response) => match response {
                Response::Error(msg) => {
                    let error_msg = String::from_utf8_lossy(&msg);
                    // Expected: operation should fail for non-existent dataset
                    tracing::info!(
                        error = %error_msg,
                        "UnmountZfs test passed - non-existent dataset rejected as expected"
                    );
                }
                Response::Success(_) => {
                    // UnmountZfs on non-existent dataset may succeed (graceful handling)
                    tracing::info!("UnmountZfs returned success for non-existent dataset");
                }
                _ => {
                    tracing::warn!(?response, "Unexpected response for UnmountZfs");
                }
            },
            Err(e) => {
                tracing::error!(error = %e, "Failed to send UnmountZfs request");
            }
        }
    }
}
