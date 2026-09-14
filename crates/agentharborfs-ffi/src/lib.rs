// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS FFI — C ABI for FSKit and other integrations
//!
//! This crate provides a C-compatible ABI for integrating AgentHarborFS
//! with platform-specific filesystem frameworks like FSKit (macOS).

pub mod c_api;

// Re-export C API functions before tests to satisfy items_after_test_module lint
pub use c_api::*;

#[cfg(test)]
mod tests {
    use super::c_api::*;
    use std::ffi::CString;

    fn create_fs() -> u64 {
        let cfg = CString::new("{\"max_memory_bytes\": 1048576, \"max_open_handles\": 128, \"max_branches\": 8, \"max_snapshots\": 8}").unwrap();
        let mut fs: u64 = 0;
        let rc = unsafe { af_fs_create(cfg.as_ptr(), &mut fs as *mut u64) } as i32;
        assert_eq!(rc, 0);
        fs
    }

    /// Verifies that files with non-UTF-8 names can be created via FFI using raw byte APIs,
    /// and that node ID resolution works correctly for directory lookups.
    #[test]
    fn test_chown_and_non_utf8_create() {
        let fs = create_fs();
        // mkdir /raw
        let d = CString::new("/raw").unwrap();
        let rc = unsafe { af_mkdir(fs, 0, d.as_ptr(), 0o755) } as i32;
        assert_eq!(rc, 0);

        // Resolve parent id
        let mut nid: u64 = 0;
        let mut pid: u64 = 0;
        let rc = unsafe {
            af_resolve_id(
                fs,
                0,
                d.as_ptr(),
                &mut nid as *mut u64,
                &mut pid as *mut u64,
            )
        } as i32;
        assert_eq!(rc, 0);

        // Create child by id with invalid UTF-8 name bytes
        let name_bytes = [0x66u8, 0x6F, 0x80, 0x6F];
        let mut child_id: u64 = 0;
        let rc = unsafe {
            af_create_child_by_id(
                fs,
                nid,
                name_bytes.as_ptr(),
                name_bytes.len(),
                0,
                0o644,
                &mut child_id as *mut u64,
            )
        } as i32;
        assert_eq!(rc, 0);
        assert!(child_id > 0);

        // Open by id
        let opts = CString::new("{\"read\":true,\"write\":true}").unwrap();
        let mut h: u64 = 0;
        let rc =
            unsafe { af_open_by_id(fs, 0, child_id, opts.as_ptr(), &mut h as *mut u64) } as i32;
        assert_eq!(rc, 0);
        unsafe { af_close(fs, 0, h) };

        // Set owner on path (percent-encoded internal path is not public; chown via path of parent not tested here)
    }

    /// Regression test: create file in branch via FFI path-based af_open,
    /// snapshot the branch, create new branch from snapshot, verify file
    /// appears in new branch's readdir. This mirrors the exact FSKit flow.
    #[test]
    fn test_ffi_branch_snapshot_roundtrip() {
        let fs = create_fs();

        // Access the core to create branches/snapshots (bypassing SSZ control plane)
        let core = {
            let instances = super::c_api::FS_INSTANCES.lock().unwrap();
            // Clone the snapshot/branch info we need
            std::sync::Arc::as_ptr(instances.get(&fs).unwrap())
        };
        let core_ref = unsafe { &*core };
        let _pid = agentharborfs_core::PID::new(0);

        // Step 1: Create initial snapshot + workspace branch (mimics prepare_fskit_workspace)
        let initial_snap = core_ref.snapshot_create(Some("initial")).unwrap();
        let workspace_branch =
            core_ref.branch_create_from_snapshot(initial_snap, Some("workspace")).unwrap();
        let branch_hex = format!("{}", workspace_branch);
        tracing::debug!("workspace branch: {branch_hex}");

        // Step 2: Create file via af_open (path-based, like Swift createItem does)
        let file_path = CString::new(format!("/branches/{}/marker.txt", branch_hex)).unwrap();
        let opts =
            CString::new(r#"{"read":true,"write":true,"create":true,"truncate":false}"#).unwrap();
        let mut h: u64 = 0;
        let rc =
            unsafe { af_open(fs, 0, file_path.as_ptr(), opts.as_ptr(), &mut h as *mut u64) } as i32;
        assert_eq!(rc, 0, "af_open create in branch should succeed");

        // Write some content
        let content = b"marker content";
        let mut written: u32 = 0;
        let rc = unsafe {
            af_write(
                fs,
                0,
                h,
                0,
                content.as_ptr(),
                content.len() as u32,
                &mut written as *mut u32,
            )
        } as i32;
        assert_eq!(rc, 0, "af_write should succeed");
        unsafe { af_close(fs, 0, h) };

        // Verify file shows in readdir of workspace branch
        let branch_dir = CString::new(format!("/branches/{}", branch_hex)).unwrap();
        let mut buf = vec![0u8; 4096];
        let mut out_len: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                branch_dir.as_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_len as *mut usize,
            )
        } as i32;
        assert_eq!(rc, 0, "af_readdir on workspace branch should succeed");
        let entries = parse_readdir_entries(&buf[..out_len]);
        tracing::debug!("workspace branch entries: {:?}", entries);
        assert!(
            entries.contains(&"marker.txt".to_string()),
            "marker.txt should appear in workspace branch"
        );

        // Step 3: Snapshot the workspace branch
        let snap = core_ref
            .snapshot_create_for_branch(workspace_branch, Some("test-snap"))
            .unwrap();
        tracing::debug!("snapshot: {snap}");

        // Step 4: Create new branch from snapshot
        let new_branch = core_ref.branch_create_from_snapshot(snap, Some("new-branch")).unwrap();
        let new_branch_hex = format!("{}", new_branch);
        tracing::debug!("new branch: {new_branch_hex}");

        // Step 5: Verify file appears in new branch via af_readdir
        let new_branch_dir = CString::new(format!("/branches/{}", new_branch_hex)).unwrap();
        let mut buf2 = vec![0u8; 4096];
        let mut out_len2: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                new_branch_dir.as_ptr(),
                buf2.as_mut_ptr(),
                buf2.len(),
                &mut out_len2 as *mut usize,
            )
        } as i32;
        assert_eq!(rc, 0, "af_readdir on new branch should succeed");
        let new_entries = parse_readdir_entries(&buf2[..out_len2]);
        tracing::debug!("new branch entries: {:?}", new_entries);
        assert!(
            new_entries.contains(&"marker.txt".to_string()),
            "marker.txt should appear in new branch after snapshot roundtrip"
        );

        // Also verify via af_resolve_id
        let new_file_path =
            CString::new(format!("/branches/{}/marker.txt", new_branch_hex)).unwrap();
        let mut nid: u64 = 0;
        let mut parent_nid: u64 = 0;
        let rc = unsafe {
            af_resolve_id(
                fs,
                0,
                new_file_path.as_ptr(),
                &mut nid as *mut u64,
                &mut parent_nid as *mut u64,
            )
        } as i32;
        assert_eq!(
            rc, 0,
            "af_resolve_id for marker.txt in new branch should succeed"
        );
    }

    fn parse_readdir_entries(buf: &[u8]) -> Vec<String> {
        let mut entries = Vec::new();
        let mut start = 0;
        for (i, &b) in buf.iter().enumerate() {
            if b == 0 {
                if i > start {
                    entries.push(String::from_utf8_lossy(&buf[start..i]).to_string());
                }
                start = i + 1;
            }
        }
        entries
    }

    /// Full end-to-end test through the SSZ control plane (af_control_request),
    /// mimicking the exact xattr RPC path that the FSKit test uses.
    #[test]
    fn test_ffi_control_plane_branch_snapshot_roundtrip() {
        use agentharborfs_proto::{Request, Response};
        use ssz::{Decode, Encode};

        let fs = create_fs();

        // Helper to send a control request and get the response
        let send_control = |req: Request| -> Response {
            let req_bytes = req.as_ssz_bytes();
            let mut resp_buf = vec![0u8; 8192];
            let mut resp_len: usize = 0;
            let rc = unsafe {
                af_control_request(
                    fs,
                    req_bytes.as_ptr(),
                    req_bytes.len(),
                    resp_buf.as_mut_ptr(),
                    resp_buf.len(),
                    &mut resp_len as *mut usize,
                )
            } as i32;
            assert_eq!(rc, 0, "af_control_request should succeed");
            Response::from_ssz_bytes(&resp_buf[..resp_len])
                .expect("SSZ decode of response should succeed")
        };

        // Step 1: Create initial snapshot (no branch_id → snapshots default branch)
        let snap_resp = send_control(Request::snapshot_create(Some("initial".to_string()), None));
        let initial_snap_id = match snap_resp {
            Response::SnapshotCreate(ref sc) => String::from_utf8(sc.snapshot.id.clone()).unwrap(),
            other => panic!("Expected SnapshotCreate response, got: {:?}", other),
        };
        tracing::debug!("initial snapshot: {initial_snap_id}");

        // Step 2: Create workspace branch from initial snapshot
        let branch_resp = send_control(Request::branch_create(
            initial_snap_id.clone(),
            Some("workspace".to_string()),
        ));
        let workspace_branch_id = match branch_resp {
            Response::BranchCreate(ref bc) => String::from_utf8(bc.branch.id.clone()).unwrap(),
            other => panic!("Expected BranchCreate response, got: {:?}", other),
        };
        tracing::debug!("workspace branch: {workspace_branch_id}");

        // Step 3: Create file via af_open (path-based, like Swift createItem does)
        let file_path =
            CString::new(format!("/branches/{}/marker.txt", workspace_branch_id)).unwrap();
        let opts =
            CString::new(r#"{"read":true,"write":true,"create":true,"truncate":false}"#).unwrap();
        let mut h: u64 = 0;
        let rc =
            unsafe { af_open(fs, 0, file_path.as_ptr(), opts.as_ptr(), &mut h as *mut u64) } as i32;
        assert_eq!(rc, 0, "af_open create in branch should succeed");

        let content = b"marker content";
        let mut written: u32 = 0;
        let rc = unsafe {
            af_write(
                fs,
                0,
                h,
                0,
                content.as_ptr(),
                content.len() as u32,
                &mut written,
            )
        } as i32;
        assert_eq!(rc, 0);
        unsafe { af_close(fs, 0, h) };

        // Verify via readdir
        let branch_dir = CString::new(format!("/branches/{}", workspace_branch_id)).unwrap();
        let mut buf = vec![0u8; 4096];
        let mut out_len: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                branch_dir.as_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_len,
            )
        } as i32;
        assert_eq!(rc, 0);
        let entries = parse_readdir_entries(&buf[..out_len]);
        tracing::debug!("workspace entries: {:?}", entries);
        assert!(entries.contains(&"marker.txt".to_string()));

        // Step 4: Snapshot the workspace branch (passing branch_id like FSKit does)
        let snap_resp2 = send_control(Request::snapshot_create(
            Some("matrix-snapshot".to_string()),
            Some(workspace_branch_id.clone()),
        ));
        let matrix_snap_id = match snap_resp2 {
            Response::SnapshotCreate(ref sc) => String::from_utf8(sc.snapshot.id.clone()).unwrap(),
            other => panic!("Expected SnapshotCreate, got: {:?}", other),
        };
        tracing::debug!("matrix snapshot: {matrix_snap_id}");

        // Step 5: Create new branch from matrix snapshot
        let branch_resp2 = send_control(Request::branch_create(
            matrix_snap_id.clone(),
            Some("new-branch".to_string()),
        ));
        let new_branch_id = match branch_resp2 {
            Response::BranchCreate(ref bc) => String::from_utf8(bc.branch.id.clone()).unwrap(),
            other => panic!("Expected BranchCreate, got: {:?}", other),
        };
        tracing::debug!("new branch: {new_branch_id}");

        // Step 6: Verify file appears in new branch via af_readdir
        let new_branch_dir = CString::new(format!("/branches/{}", new_branch_id)).unwrap();
        let mut buf2 = vec![0u8; 4096];
        let mut out_len2: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                new_branch_dir.as_ptr(),
                buf2.as_mut_ptr(),
                buf2.len(),
                &mut out_len2,
            )
        } as i32;
        assert_eq!(rc, 0, "af_readdir on new branch should succeed");
        let new_entries = parse_readdir_entries(&buf2[..out_len2]);
        tracing::debug!("new branch entries: {:?}", new_entries);
        assert!(
            new_entries.contains(&"marker.txt".to_string()),
            "marker.txt should appear in new branch after snapshot roundtrip via control plane"
        );
    }

    /// Verifies that directory listing (readdir) and file attribute retrieval (getattr)
    /// work correctly on the root directory through the FFI layer.
    #[test]
    fn test_basic_readdir_and_attrs() {
        let fs = create_fs();
        let path = CString::new("/").unwrap();
        let mut buf = vec![0u8; 4096];
        let mut out_len: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                path.as_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_len as *mut usize,
            )
        } as i32;
        assert_eq!(rc, 0);

        // getattr root
        let mut abuf = vec![0u8; 64];
        let rc = unsafe { af_getattr(fs, 0, path.as_ptr(), abuf.as_mut_ptr(), abuf.len()) } as i32;
        assert_eq!(rc, 0);
    }

    /// Verifies that file metadata operations (chmod, utimens, rename) and extended attribute
    /// operations (set, get, list) work correctly through the FFI layer.
    #[test]
    fn test_set_mode_times_rename_and_xattr() {
        let fs = create_fs();
        let fname = CString::new("/file").unwrap();
        // Create via open(create=true)
        let opts = CString::new("{\"read\":true,\"write\":true,\"create\":true,\"truncate\":true}")
            .unwrap();
        let mut h: u64 = 0;
        let rc =
            unsafe { af_open(fs, 0, fname.as_ptr(), opts.as_ptr(), &mut h as *mut u64) } as i32;
        assert_eq!(rc, 0);
        unsafe { af_close(fs, 0, h) };

        // chmod
        let rc = unsafe { af_set_mode(fs, 0, fname.as_ptr(), 0o600) } as i32;
        assert_eq!(rc, 0);
        // utimens
        let rc = unsafe { af_set_times(fs, 0, fname.as_ptr(), 10, 10, 10, 1) } as i32;
        assert_eq!(rc, 0);

        // xattr set/get/list
        let key = CString::new("user.test").unwrap();
        let val = b"value";
        let rc =
            unsafe { af_xattr_set(fs, 0, fname.as_ptr(), key.as_ptr(), val.as_ptr(), val.len()) }
                as i32;
        assert_eq!(rc, 0);
        let mut vbuf = vec![0u8; 32];
        let mut vlen: usize = 0;
        let rc = unsafe {
            af_xattr_get(
                fs,
                0,
                fname.as_ptr(),
                key.as_ptr(),
                vbuf.as_mut_ptr(),
                vbuf.len(),
                &mut vlen as *mut usize,
            )
        } as i32;
        assert_eq!(rc, 0);
        assert_eq!(&vbuf[..vlen], val);
        let mut lbuf = vec![0u8; 64];
        let mut llen: usize = 0;
        let rc = unsafe {
            af_xattr_list(
                fs,
                0,
                fname.as_ptr(),
                lbuf.as_mut_ptr(),
                lbuf.len(),
                &mut llen as *mut usize,
            )
        } as i32;
        assert_eq!(rc, 0);

        // rename
        let newname = CString::new("/file2").unwrap();
        let rc = unsafe { af_rename(fs, 0, fname.as_ptr(), newname.as_ptr()) } as i32;
        assert_eq!(rc, 0);
    }

    /// Verifies that af_readdir("/") includes synthetic "branches" entry, and that
    /// af_resolve_id and af_getattr work for synthetic branch paths.
    #[test]
    fn test_readdir_root_includes_branches_and_branch_resolution() {
        let fs = create_fs();

        // readdir("/") should include "branches"
        let root = CString::new("/").unwrap();
        let mut buf = vec![0u8; 4096];
        let mut out_len: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                root.as_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut out_len,
            )
        } as i32;
        assert_eq!(rc, 0, "af_readdir on root should succeed");

        // Parse NUL-terminated entries
        let mut entries = Vec::new();
        let mut offset = 0;
        while offset < out_len {
            let start = offset;
            while offset < out_len && buf[offset] != 0 {
                offset += 1;
            }
            if offset > start {
                entries.push(String::from_utf8_lossy(&buf[start..offset]).to_string());
            }
            offset += 1; // skip NUL
        }
        assert!(
            entries.iter().any(|e| e == "branches"),
            "readdir root should include 'branches', got: {:?}",
            entries
        );

        // af_resolve_id("/branches") should return a valid synthetic ID
        let branches_path = CString::new("/branches").unwrap();
        let mut node_id: u64 = 0;
        let mut parent_id: u64 = 0;
        let rc =
            unsafe { af_resolve_id(fs, 0, branches_path.as_ptr(), &mut node_id, &mut parent_id) }
                as i32;
        assert_eq!(rc, 0, "af_resolve_id for /branches should succeed");
        assert_eq!(node_id, 0xAF_B0A0_0000, "branches container node ID");
        assert_eq!(
            parent_id, 2,
            "branches parent should be FSKit rootDirectory (2)"
        );

        // af_getattr("/branches") should return synthetic directory attributes
        let mut attr_buf = vec![0u8; 64];
        let rc = unsafe {
            af_getattr(
                fs,
                0,
                branches_path.as_ptr(),
                attr_buf.as_mut_ptr(),
                attr_buf.len(),
            )
        } as i32;
        assert_eq!(rc, 0, "af_getattr for /branches should succeed");
        // file_type at offset 8 should be 1 (directory)
        assert_eq!(attr_buf[8], 1, "branches should be a directory");

        // Create a branch and verify /branches/<id> resolves
        let snap_path = CString::new("initial").unwrap();
        let mut snap_id = AfSnapshotId { bytes: [0u8; 16] };
        let rc = unsafe { af_snapshot_create(fs, snap_path.as_ptr(), &mut snap_id) } as i32;
        assert_eq!(rc, 0, "snapshot create should succeed");

        let branch_name = CString::new("test-branch").unwrap();
        let mut branch_id = AfBranchId { id: 0 };
        let rc = unsafe {
            af_branch_create_from_snapshot(fs, snap_id, branch_name.as_ptr(), &mut branch_id)
        } as i32;
        assert_eq!(rc, 0, "branch create should succeed");

        // Format the branch path
        let branch_hex = format!("{:016x}", branch_id.id);
        let branch_path = CString::new(format!("/branches/{}", branch_hex)).unwrap();

        // af_resolve_id for branch root
        let mut bnode_id: u64 = 0;
        let mut bparent_id: u64 = 0;
        let rc =
            unsafe { af_resolve_id(fs, 0, branch_path.as_ptr(), &mut bnode_id, &mut bparent_id) }
                as i32;
        assert_eq!(rc, 0, "af_resolve_id for branch root should succeed");
        assert_ne!(bnode_id, 0, "branch node ID should be non-zero");

        // af_getattr for branch root
        let mut battr_buf = vec![0u8; 64];
        let rc = unsafe {
            af_getattr(
                fs,
                0,
                branch_path.as_ptr(),
                battr_buf.as_mut_ptr(),
                battr_buf.len(),
            )
        } as i32;
        assert_eq!(rc, 0, "af_getattr for branch root should succeed");
        assert_eq!(battr_buf[8], 1, "branch root should be a directory");

        // readdir("/branches") should include the branch ID
        let branches_cstr = CString::new("/branches").unwrap();
        let mut bbuf = vec![0u8; 4096];
        let mut bout_len: usize = 0;
        let rc = unsafe {
            af_readdir(
                fs,
                0,
                branches_cstr.as_ptr(),
                bbuf.as_mut_ptr(),
                bbuf.len(),
                &mut bout_len,
            )
        } as i32;
        assert_eq!(rc, 0, "af_readdir on /branches should succeed");

        let mut branch_entries = Vec::new();
        let mut boff = 0;
        while boff < bout_len {
            let start = boff;
            while boff < bout_len && bbuf[boff] != 0 {
                boff += 1;
            }
            if boff > start {
                branch_entries.push(String::from_utf8_lossy(&bbuf[start..boff]).to_string());
            }
            boff += 1;
        }
        assert!(
            branch_entries.iter().any(|e| e == &branch_hex),
            "readdir /branches should include branch ID '{}', got: {:?}",
            branch_hex,
            branch_entries
        );
    }
}
