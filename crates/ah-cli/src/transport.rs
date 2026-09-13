// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use agentharborfs_proto::messages::{Request, Response};
use anyhow::{Result, anyhow};
use ssz::{Decode, Encode};
#[cfg(unix)]
use std::os::fd::AsRawFd; // for as_raw_fd on opened control file
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;

/// Convert String to Vec<u8> for SSZ encoding
#[allow(dead_code)]
fn string_to_bytes(s: String) -> Vec<u8> {
    s.into_bytes()
}

/// Convert Vec<u8> to String for CLI usage
#[allow(dead_code)]
fn bytes_to_string(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|e| anyhow!("Invalid UTF-8 in response: {}", e))
}

/// Build a snapshot create request
pub fn build_snapshot_create_request(name: Option<String>) -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::snapshot_create(name, None)
}

/// Build a snapshot list request
pub fn build_snapshot_list_request() -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::snapshot_list()
}

/// Build a branch create request
pub fn build_branch_create_request(
    from: String,
    name: Option<String>,
) -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::branch_create(from, name)
}

/// Build a branch list request
pub fn build_branch_list_request() -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::branch_list()
}

/// Build a branch delete request
pub fn build_branch_delete_request(branch: String, force: bool) -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::branch_delete(branch, force)
}

/// Build an interpose get request
pub fn build_interpose_get_request(key: String) -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::interpose_setget(key, None)
}

/// Build an interpose set request
pub fn build_interpose_set_request(key: String, value: String) -> agentharborfs_proto::Request {
    agentharborfs_proto::Request::interpose_setget(key, Some(value))
}

/// Platform-specific transport for communicating with AgentHarborFS adapters
#[derive(Clone)]
pub enum ControlTransport {
    #[cfg(unix)]
    Fuse { mount_point: PathBuf },
    #[cfg(target_os = "macos")]
    FSKit { mount_point: PathBuf },
    #[cfg(windows)]
    WinFsp { volume_path: String },
}

impl ControlTransport {
    pub fn new(mount_point: PathBuf) -> Result<Self> {
        // macOS carries BOTH the FUSE (macFUSE, ioctl on the control file) and
        // the FSKit (native AgentHarborFS, xattr RPC) backends. A live FSKit
        // mount serves a read-only `.agentharborfs/control` pseudo-file that cannot be
        // opened `O_RDWR`, so the FUSE ioctl path fails with EACCES against it.
        // Detect the AgentHarborFS filesystem type and route to the xattr
        // transport so `ah agent branch {list,create,delete}` work against a
        // real FSKit mount on this host.
        #[cfg(target_os = "macos")]
        {
            if Self::is_fskit_mount(&mount_point) {
                Ok(ControlTransport::FSKit { mount_point })
            } else {
                Ok(ControlTransport::Fuse { mount_point })
            }
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Ok(ControlTransport::Fuse { mount_point })
        }

        #[cfg(windows)]
        {
            // Convert path to Windows volume format (e.g., "X:")
            let volume_path = mount_point.to_string_lossy().to_string();
            if !volume_path.ends_with(':') && !volume_path.ends_with(":\\") {
                return Err(anyhow!(
                    "Windows mount point must be a drive letter (e.g., X:)"
                ));
            }
            Ok(ControlTransport::WinFsp {
                volume_path: volume_path.trim_end_matches('\\').to_string(),
            })
        }
    }

    /// Create an FSKit xattr-based transport (macOS only).
    /// Uses setxattr/getxattr on `<mount>/.agentharborfs/control` with the
    /// `user.afs.rpc` extended attribute for SSZ-encoded RPC.
    #[cfg(target_os = "macos")]
    pub fn new_fskit(mount_point: PathBuf) -> Result<Self> {
        Ok(ControlTransport::FSKit { mount_point })
    }

    /// Return true when `mount_point` sits on a native AgentHarborFS (FSKit)
    /// filesystem, as reported by `statfs(2)`'s `f_fstypename`. Used to pick the
    /// xattr transport over the macFUSE ioctl transport on macOS.
    #[cfg(target_os = "macos")]
    fn is_fskit_mount(mount_point: &std::path::Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = std::ffi::CString::new(mount_point.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `statfs` fills a zeroed `libc::statfs`; we only read the
        // NUL-terminated `f_fstypename` field on success.
        let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c_path.as_ptr(), &mut sfs) } != 0 {
            return false;
        }
        let fstype = unsafe { std::ffi::CStr::from_ptr(sfs.f_fstypename.as_ptr()) };
        fstype.to_str() == Ok("AgentHarborFS")
    }
}

/// Send a control request to the AgentHarborFS adapter
pub async fn send_control_request(
    transport: ControlTransport,
    request: Request,
) -> Result<Response> {
    match transport {
        #[cfg(unix)]
        ControlTransport::Fuse { mount_point } => {
            send_fuse_control_request(mount_point, request).await
        }
        #[cfg(target_os = "macos")]
        ControlTransport::FSKit { mount_point } => {
            send_fskit_control_request(mount_point, request).await
        }
        #[cfg(windows)]
        ControlTransport::WinFsp { volume_path } => {
            send_winfsp_control_request(volume_path, request).await
        }
    }
}

#[cfg(unix)]
async fn send_fuse_control_request(
    mount_point: PathBuf,
    request: Request,
) -> Result<agentharborfs_proto::Response> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::fs;

    // Path to the control file
    let control_path = mount_point.join(".agentharborfs").join("control");

    // Check if control file exists
    if !control_path.exists() {
        return Err(anyhow!(
            "AgentHarborFS control file not found at {:?}",
            control_path
        ));
    }

    // Check permissions (should be restricted)
    let metadata = fs::metadata(&control_path).await?;
    let permissions = metadata.permissions();
    let mode = permissions.mode();

    // For security, the control file should have restricted permissions
    // (typically root:root with 0600 or similar)
    if mode & 0o077 != 0 {
        tracing::warn!(
            "Warning: control file has overly permissive permissions: {:o}",
            mode
        );
    }

    // Encode request to SSZ
    let request_bytes = request.as_ssz_bytes();
    if request_bytes.len() + 4 > 4096 {
        return Err(anyhow!(
            "control request too large ({} bytes)",
            request_bytes.len()
        ));
    }
    let mut buffer = Vec::with_capacity(4096);
    buffer.extend_from_slice(&(request_bytes.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&request_bytes);
    buffer.resize(4096, 0);

    // Define ioctl command (must match FUSE adapter)
    const AGENTHARBORFS_IOCTL_CMD: u32 = 0xD000_4146; // _IOWR('A','F',4096)

    // Use nix crate for ioctl
    let fd = nix::fcntl::open(
        &control_path,
        nix::fcntl::OFlag::O_RDWR,
        nix::sys::stat::Mode::empty(),
    )
    .map_err(|e| anyhow!("Failed to open control file: {}", e))?;

    // Call ioctl with buffer containing request, ioctl will overwrite with response
    // Note: We use `as _` because ioctl request type differs between glibc and musl
    let result = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            AGENTHARBORFS_IOCTL_CMD as _,
            buffer.as_mut_ptr() as *mut libc::c_void,
        )
    };

    if result < 0 {
        let errno = nix::errno::Errno::last_raw();
        let _ = nix::unistd::close(fd);
        return Err(anyhow!("ioctl failed with errno {}", errno));
    }

    // Close file descriptor
    let _ = nix::unistd::close(fd);

    if buffer.len() < 4 {
        return Err(anyhow!("control response truncated"));
    }
    let mut len_bytes = [0u8; 4];
    len_bytes.copy_from_slice(&buffer[..4]);
    let response_len = u32::from_le_bytes(len_bytes) as usize;
    if response_len == 0 || 4 + response_len > buffer.len() {
        return Err(anyhow!("invalid response length {}", response_len));
    }
    let response = Response::from_ssz_bytes(&buffer[4..4 + response_len])
        .map_err(|e| anyhow!("Failed to decode SSZ response: {:?}", e))?;

    Ok(response)
}

#[cfg(target_os = "macos")]
async fn send_fskit_control_request(
    mount_point: PathBuf,
    request: Request,
) -> Result<agentharborfs_proto::Response> {
    use std::ffi::CString;

    // The FSKit extension intercepts the `user.afs.rpc` xattr on ANY item and
    // routes it through the in-process FsCore (see AgentHarborFsVolume.swift). We use
    // the mount ROOT directory as the RPC target — matching the working
    // `FSKitControlClient` in `ah-fs-snapshots` — because the synthetic
    // `.agentharborfs/control` pseudo-file is read-only and rejects `setxattr`
    // (EPERM). We still require `.agentharborfs/control` to exist as the liveness
    // signal that the volume is mounted.
    let liveness_marker = mount_point.join(".agentharborfs").join("control");
    let control_path = mount_point.clone();

    if !liveness_marker.exists() {
        return Err(anyhow!(
            "AgentHarborFS control file not found at {:?}. \
             The filesystem must be mounted before issuing control operations.",
            liveness_marker
        ));
    }

    // Encode request to SSZ with 4-byte LE length prefix
    let request_bytes = request.as_ssz_bytes();
    let mut buffer = Vec::with_capacity(4 + request_bytes.len());
    buffer.extend_from_slice(&(request_bytes.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&request_bytes);

    let c_path = CString::new(
        control_path
            .to_str()
            .ok_or_else(|| anyhow!("control path is not valid UTF-8"))?,
    )?;
    let c_xattr_name = CString::new("user.afs.rpc")?;

    // Set the xattr with the request payload
    let rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c_xattr_name.as_ptr(),
            buffer.as_ptr() as *const libc::c_void,
            buffer.len(),
            0, // position (macOS-specific, unused)
            0, // options
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow!("setxattr on control file failed: {}", err));
    }

    // Read back the response via getxattr.
    // First, query the size by passing a null buffer.
    let size = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_xattr_name.as_ptr(),
            std::ptr::null_mut(),
            0,
            0, // position
            0, // options
        )
    };
    if size < 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow!(
            "getxattr size query on control file failed: {}",
            err
        ));
    }

    let size = size as usize;
    let mut resp_buf = vec![0u8; size];
    let read = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_xattr_name.as_ptr(),
            resp_buf.as_mut_ptr() as *mut libc::c_void,
            size,
            0, // position
            0, // options
        )
    };
    if read < 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow!("getxattr read on control file failed: {}", err));
    }
    let read = read as usize;
    resp_buf.truncate(read);

    // Decode framed response: 4-byte LE length + SSZ
    if resp_buf.len() < 4 {
        return Err(anyhow!(
            "control response truncated ({} bytes)",
            resp_buf.len()
        ));
    }
    let mut len_bytes = [0u8; 4];
    len_bytes.copy_from_slice(&resp_buf[..4]);
    let response_len = u32::from_le_bytes(len_bytes) as usize;
    if response_len == 0 || 4 + response_len > resp_buf.len() {
        return Err(anyhow!("invalid response length {}", response_len));
    }

    Response::from_ssz_bytes(&resp_buf[4..4 + response_len])
        .map_err(|e| anyhow!("Failed to decode SSZ response: {:?}", e))
}

#[cfg(windows)]
async fn send_winfsp_control_request(
    volume_path: String,
    request: Request,
) -> Result<agentharborfs_proto::Response> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    // Encode request to SSZ
    let request_bytes = request.as_ssz_bytes();
    if request_bytes.len() + 4 > 4096 {
        return Err(anyhow!(
            "control request too large ({} bytes)",
            request_bytes.len()
        ));
    }

    let drive = volume_path.trim_end_matches('\\').trim_end_matches(':');
    let control_path = format!("{}:\\.agentharborfs\\control", drive);
    let file =
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&control_path)
            .map_err(|err| {
                anyhow!(
                    "failed to open AgentHarborFS control file {}: {}",
                    control_path,
                    err
                )
            })?;

    let mut buffer = Vec::with_capacity(4096);
    buffer.extend_from_slice(&(request_bytes.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&request_bytes);
    buffer.resize(4096, 0);

    // WinFSP requires a control code with custom DeviceType bit 0x8000 set and METHOD_BUFFERED.
    // Equivalent to CTL_CODE(0x8000, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS).
    const AGENTHARBORFS_IOCTL_CMD: u32 = 0x8000_2000;
    let mut bytes_returned = 0u32;
    let result = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            AGENTHARBORFS_IOCTL_CMD,
            buffer.as_mut_ptr() as *mut core::ffi::c_void,
            buffer.len() as u32,
            buffer.as_mut_ptr() as *mut core::ffi::c_void,
            buffer.len() as u32,
            &mut bytes_returned as *mut u32,
            core::ptr::null_mut(),
        )
    };

    if result == 0 {
        return Err(anyhow!(
            "DeviceIoControl failed for {}: {}",
            control_path,
            std::io::Error::last_os_error()
        ));
    }

    if buffer.len() < 4 {
        return Err(anyhow!("control response truncated"));
    }
    let mut len_bytes = [0u8; 4];
    len_bytes.copy_from_slice(&buffer[..4]);
    let response_len = u32::from_le_bytes(len_bytes) as usize;
    if response_len == 0 || 4 + response_len > buffer.len() {
        return Err(anyhow!("invalid response length {}", response_len));
    }

    Response::from_ssz_bytes(&buffer[4..4 + response_len])
        .map_err(|e| anyhow!("Failed to decode SSZ response: {:?}", e))
}
