// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Probe-gated OS retarget helpers for editor support.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxRetargetPlan {
    pub editor_pid: u32,
    pub source_path: std::path::PathBuf,
    pub target_path: std::path::PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsRetargetPlan {
    pub editor_pid: u32,
    pub device_map_directory: String,
    pub drive: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetargetAttempt {
    Retargeted(String),
    Blocked(String),
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{LinuxRetargetPlan, RetargetAttempt};
    use std::{ffi::CString, fs, io, os::fd::RawFd, path::PathBuf};

    const CAP_SYS_ADMIN: u8 = 21;
    const OPEN_TREE_CLONE: libc::c_uint = 0x0000_0001;
    const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x0000_0004;

    pub fn attempt(plan: &LinuxRetargetPlan) -> RetargetAttempt {
        match attempt_inner(plan) {
            Ok(message) => RetargetAttempt::Retargeted(message),
            Err(message) => RetargetAttempt::Blocked(message),
        }
    }

    fn attempt_inner(plan: &LinuxRetargetPlan) -> Result<String, String> {
        let source = fs::canonicalize(&plan.source_path).map_err(|err| {
            format!(
                "blocked: retarget source '{}' is not available: {err}",
                plan.source_path.display()
            )
        })?;
        if !source.is_dir() {
            return Err(format!(
                "blocked: retarget source '{}' is not a directory",
                source.display()
            ));
        }
        if !plan.target_path.is_absolute() {
            return Err(format!(
                "blocked: editor namespace target '{}' must be absolute",
                plan.target_path.display()
            ));
        }

        let pid = plan.editor_pid as libc::pid_t;
        let pidfd = pidfd_open(pid).map_err(|err| {
            format!(
                "blocked: pidfd_open({}) failed with {}",
                plan.editor_pid,
                errno_message(err)
            )
        })?;
        let user_ns = open_fd(format!("/proc/{}/ns/user", plan.editor_pid)).map_err(|err| {
            format!(
                "blocked: opening /proc/{}/ns/user failed with {}",
                plan.editor_pid,
                errno_message(err)
            )
        })?;
        let mnt_ns = open_fd(format!("/proc/{}/ns/mnt", plan.editor_pid)).map_err(|err| {
            format!(
                "blocked: opening /proc/{}/ns/mnt failed with {}",
                plan.editor_pid,
                errno_message(err)
            )
        })?;

        let user_ns_matches_self = namespace_matches_self("user", plan.editor_pid);
        let mnt_ns_matches_self = namespace_matches_self("mnt", plan.editor_pid);

        if !has_cap_sys_admin_effective() {
            return Err(format!(
                "blocked: daemon lacks CAP_SYS_ADMIN in its effective capability set; \
                 pidfd_open and namespace FDs succeeded for pid {}, but Linux mount retarget \
                 requires CAP_SYS_ADMIN in the editor user namespace",
                plan.editor_pid
            ));
        }

        let source_c = cstring_path(&source)?;
        let tree_fd = open_tree_clone(&source_c).map_err(|err| {
            format!(
                "blocked: open_tree('{}', OPEN_TREE_CLONE) failed with {}",
                source.display(),
                errno_message(err)
            )
        })?;

        let target_c = cstring_path(&plan.target_path)?;
        let result = fork_and_move_mount(
            tree_fd.as_raw_fd(),
            user_ns.as_raw_fd(),
            mnt_ns.as_raw_fd(),
            &target_c,
            user_ns_matches_self,
            mnt_ns_matches_self,
        )
        .map_err(|err| {
            format!(
                "blocked: setns/open_tree/move_mount retarget into pid {} namespace failed with {}",
                plan.editor_pid,
                errno_message(err)
            )
        })?;

        if result != 0 {
            return Err(format!(
                "blocked: retarget child exited unsuccessfully with status {result}"
            ));
        }

        drop(tree_fd);
        drop(mnt_ns);
        drop(user_ns);
        drop(pidfd);

        Ok(format!(
            "retargeted: moved clone of '{}' onto '{}' inside pid {} mount namespace",
            source.display(),
            plan.target_path.display(),
            plan.editor_pid
        ))
    }

    fn pidfd_open(pid: libc::pid_t) -> io::Result<Fd> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        fd_result(fd as RawFd)
    }

    fn open_tree_clone(path: &CString) -> io::Result<Fd> {
        let fd = unsafe {
            libc::syscall(
                libc::SYS_open_tree,
                libc::AT_FDCWD,
                path.as_ptr(),
                OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC,
            )
        };
        fd_result(fd as RawFd)
    }

    fn open_fd(path: String) -> io::Result<Fd> {
        let path = CString::new(path).expect("proc namespace paths do not contain NUL");
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        fd_result(fd)
    }

    fn fd_result(fd: RawFd) -> io::Result<Fd> {
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Fd(fd))
        }
    }

    fn fork_and_move_mount(
        tree_fd: RawFd,
        user_ns_fd: RawFd,
        mnt_ns_fd: RawFd,
        target: &CString,
        user_ns_matches_self: bool,
        mnt_ns_matches_self: bool,
    ) -> io::Result<i32> {
        let mut pipe = [0; 2];
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let read_fd = Fd(pipe[0]);
        let write_fd = Fd(pipe[1]);

        let child = unsafe { libc::fork() };
        if child < 0 {
            return Err(io::Error::last_os_error());
        }
        if child == 0 {
            drop(read_fd);
            let errno = child_retarget(
                tree_fd,
                user_ns_fd,
                mnt_ns_fd,
                target,
                user_ns_matches_self,
                mnt_ns_matches_self,
            );
            let bytes = errno.to_ne_bytes();
            let _ =
                unsafe { libc::write(write_fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
            unsafe { libc::_exit(if errno == 0 { 0 } else { 1 }) };
        }

        drop(write_fd);
        let mut child_errno = [0_u8; std::mem::size_of::<i32>()];
        let mut offset = 0;
        while offset < child_errno.len() {
            let read = unsafe {
                libc::read(
                    read_fd.as_raw_fd(),
                    child_errno[offset..].as_mut_ptr().cast(),
                    child_errno.len() - offset,
                )
            };
            if read < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if read == 0 {
                break;
            }
            offset += read as usize;
        }

        let mut status = 0;
        loop {
            let waited = unsafe { libc::waitpid(child, &mut status, 0) };
            if waited == child {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }

        let errno = i32::from_ne_bytes(child_errno);
        if errno != 0 {
            Err(io::Error::from_raw_os_error(errno))
        } else if libc::WIFEXITED(status) {
            Ok(libc::WEXITSTATUS(status))
        } else {
            Ok(status)
        }
    }

    fn child_retarget(
        tree_fd: RawFd,
        user_ns_fd: RawFd,
        mnt_ns_fd: RawFd,
        target: &CString,
        user_ns_matches_self: bool,
        mnt_ns_matches_self: bool,
    ) -> i32 {
        if !user_ns_matches_self && unsafe { libc::setns(user_ns_fd, libc::CLONE_NEWUSER) } != 0 {
            return errno();
        }
        if !mnt_ns_matches_self && unsafe { libc::setns(mnt_ns_fd, libc::CLONE_NEWNS) } != 0 {
            return errno();
        }
        let moved = unsafe {
            libc::syscall(
                libc::SYS_move_mount,
                tree_fd,
                c"".as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                MOVE_MOUNT_F_EMPTY_PATH,
            )
        };
        if moved != 0 {
            return errno();
        }
        0
    }

    fn has_cap_sys_admin_effective() -> bool {
        let Ok(status) = fs::read_to_string("/proc/self/status") else {
            return false;
        };
        status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:"))
            .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
            .is_some_and(|caps| (caps & (1_u64 << CAP_SYS_ADMIN)) != 0)
    }

    fn namespace_matches_self(kind: &str, pid: u32) -> bool {
        let self_path = PathBuf::from(format!("/proc/self/ns/{kind}"));
        let target_path = PathBuf::from(format!("/proc/{pid}/ns/{kind}"));
        fs::read_link(self_path).ok() == fs::read_link(target_path).ok()
    }

    fn cstring_path(path: &std::path::Path) -> Result<CString, String> {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            format!(
                "blocked: path '{}' contains a NUL byte and cannot be passed to Linux mount APIs",
                path.display()
            )
        })
    }

    fn errno() -> i32 {
        io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
    }

    fn errno_message(err: io::Error) -> String {
        match err.raw_os_error() {
            Some(errno) => format!("errno={errno} ({err})"),
            None => err.to_string(),
        }
    }

    #[derive(Debug)]
    struct Fd(RawFd);

    impl Fd {
        fn as_raw_fd(&self) -> RawFd {
            self.0
        }
    }

    impl Drop for Fd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe {
                    libc::close(self.0);
                }
                self.0 = -1;
            }
        }
    }
}

pub fn linux_retarget_enabled() -> bool {
    std::env::var("AH_ENABLE_LINUX_SANDBOX_RETARGET")
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "on"))
        .unwrap_or(false)
}

pub fn windows_retarget_enabled() -> bool {
    std::env::var("AH_ENABLE_WINDOWS_SANDBOX_RETARGET")
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "on"))
        .unwrap_or(false)
}

pub fn attempt_linux_retarget(plan: &LinuxRetargetPlan) -> RetargetAttempt {
    #[cfg(target_os = "linux")]
    {
        linux::attempt(plan)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = plan;
        RetargetAttempt::Blocked(
            "blocked: live sandbox retarget is currently implemented only on Linux".to_string(),
        )
    }
}

/// Live NT objects backing each retargeted `<device-map-dir>\<drive>`
/// symbolic link, keyed by `"<directory>|<drive>"`.
///
/// The drive symlink created by a retarget is a **temporary** NT object:
/// the object manager unlinks its name from the private device-map
/// directory as soon as the last handle to it closes.  Dropping the
/// guard returned by `retarget_process_device_map` would therefore
/// delete the retarget the instant this function returned, leaving the
/// editor process resolving the drive letter through the shadow
/// directory to the real host volume.  Parking the guard here keeps it
/// alive; re-targeting the same drive drops the previous guard (after
/// the new symlink has replaced it), so nothing accumulates beyond one
/// object per live redirect.
#[allow(clippy::type_complexity)]
static WINDOWS_RETARGET_HANDLES: std::sync::OnceLock<
    std::sync::Mutex<
        std::collections::HashMap<
            String,
            ah_sandbox_windows::device_map_per_process::DeviceMapHandles,
        >,
    >,
> = std::sync::OnceLock::new();

pub fn attempt_windows_retarget(plan: &WindowsRetargetPlan) -> RetargetAttempt {
    let result = ah_sandbox_windows::device_map_per_process::retarget_process_device_map(
        &ah_sandbox_windows::device_map_per_process::DeviceMapRetargetPlan {
            editor_pid: plan.editor_pid,
            directory: plan.device_map_directory.clone(),
            drive: plan.drive.clone(),
            target: plan.target.clone(),
        },
    );
    match result {
        Ok((report, handles)) => {
            let key = format!("{}|{}", plan.device_map_directory, plan.drive);
            let store = WINDOWS_RETARGET_HANDLES
                .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
            if let Ok(mut map) = store.lock() {
                // Insert first, then drop the superseded guard: the new
                // symlink has already replaced the old name, so the old
                // guard's close is a pure resource release.
                let _previous = map.insert(key, handles);
            }
            RetargetAttempt::Retargeted(report.message)
        }
        Err(err) => RetargetAttempt::Blocked(err.blocked_message()),
    }
}

pub fn derive_windows_retarget_plan(
    editor_pid: u32,
    target_branch_id: &str,
) -> Result<WindowsRetargetPlan, String> {
    let device_map_directory = required_env("AH_WINDOWS_SANDBOX_RETARGET_DEVICE_MAP_DIR")?;
    let drive = std::env::var("AH_WINDOWS_SANDBOX_RETARGET_DRIVE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "W:".to_string());
    let target = std::env::var("AH_WINDOWS_SANDBOX_RETARGET_TARGET").map_err(|_| {
        format!(
            "blocked: AH_WINDOWS_SANDBOX_RETARGET_TARGET must name the target NT object path for branch '{target_branch_id}'"
        )
    })?;
    if target.trim().is_empty() {
        return Err(format!(
            "blocked: AH_WINDOWS_SANDBOX_RETARGET_TARGET must not be empty for branch '{target_branch_id}'"
        ));
    }

    Ok(WindowsRetargetPlan {
        editor_pid,
        device_map_directory,
        drive,
        target,
    })
}

pub fn derive_branch_source_path(
    workspace_path: Option<&Path>,
    current_branch_id: &str,
    target_branch_id: &str,
) -> Option<PathBuf> {
    if let Ok(source_path) = std::env::var("AH_LINUX_SANDBOX_RETARGET_SOURCE_PATH") {
        if !source_path.trim().is_empty() {
            return Some(PathBuf::from(source_path));
        }
    }

    let workspace_path = workspace_path?;
    let mut rebuilt = PathBuf::new();
    let mut components = workspace_path.components().peekable();
    while let Some(component) = components.next() {
        rebuilt.push(component.as_os_str());
        if component.as_os_str() == "branches" {
            let Some(branch_component) = components.peek() else {
                continue;
            };
            if branch_component.as_os_str() == current_branch_id {
                let _ = components.next();
                rebuilt.push(target_branch_id);
                for rest in components {
                    rebuilt.push(rest.as_os_str());
                }
                return Some(rebuilt);
            }
        }
    }

    None
}

pub fn target_mount_path(workspace_path: Option<&Path>) -> Option<PathBuf> {
    if let Ok(target_path) = std::env::var("AH_LINUX_SANDBOX_RETARGET_TARGET_PATH") {
        if !target_path.trim().is_empty() {
            return Some(PathBuf::from(target_path));
        }
    }
    workspace_path.map(PathBuf::from).or_else(|| Some(PathBuf::from("/workspace")))
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("blocked: {name} must be set for Windows device-map retarget"))
}
