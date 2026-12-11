// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core traits for process containment.
//!
//! This module defines the [`ProcessContainer`] and [`ContainedProcess`] traits
//! that provide a platform-agnostic interface for containing and managing
//! groups of processes. These traits are designed to abstract over different
//! containment mechanisms such as Linux cgroups, Windows Job Objects, and
//! Unix process groups.
//!
//! # Architecture
//!
//! The containment system is split into two traits:
//!
//! - [`ProcessContainer`]: A factory for creating contained process groups.
//!   It spawns commands within a containment boundary and reports the
//!   available containment tier.
//!
//! - [`ContainedProcess`]: Represents an active contained process or group
//!   of processes. It provides operations for listing PIDs, freezing/thawing,
//!   killing, and waiting for process termination.
//!
//! # Platform Implementations
//!
//! Platform-specific implementations will be provided in separate modules:
//!
//! - **Linux cgroup v2**: Full containment with atomic freeze/kill
//! - **Windows Job Objects**: Full or partial containment depending on nesting
//! - **Unix process groups**: Minimal containment as a fallback

use crate::error::ContainError;
use crate::id::ContainerId;
use crate::tier::ContainmentTier;
use std::process::Command;
use std::time::Duration;

/// How a pause stopped every process of a containment (Agent Session
/// Supervision §4, "Pausing and resuming a daemon-launched session"). A
/// resume undoes the mechanism the pause used, so the mechanism is part of
/// the pause's answer and of the paused state a supervisor records; its
/// [`Self::as_str`] form is what both carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PauseMechanism {
    /// The Linux session cgroup was frozen through the cgroup v2
    /// `cgroup.freeze` interface; a resume thaws it.
    CgroupFreeze,
    /// Every process of the tree was stopped with `SIGSTOP`; a resume sends
    /// `SIGCONT` to the same members.
    SignalStop,
    /// Every thread of every process of a Windows Job Object was suspended;
    /// a resume resumes them.
    JobSuspend,
}

impl PauseMechanism {
    /// Every mechanism, in the order a controller prefers them.
    pub const ALL: [Self; 3] = [Self::CgroupFreeze, Self::SignalStop, Self::JobSuspend];

    /// The name the answer and the recorded paused state carry
    /// (`cgroup-freeze`, `signal-stop`, `job-suspend`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CgroupFreeze => "cgroup-freeze",
            Self::SignalStop => "signal-stop",
            Self::JobSuspend => "job-suspend",
        }
    }

    /// The mechanism `name` ([`Self::as_str`]) names, if any.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mechanism| mechanism.as_str() == name)
    }
}

impl std::fmt::Display for PauseMechanism {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A factory trait for creating process containers.
///
/// Implementations of this trait are responsible for setting up the containment
/// infrastructure (e.g., creating cgroups, Job Objects) and spawning processes
/// within that containment.
///
/// # Thread Safety
///
/// This trait requires `Send + Sync` to allow the container factory to be
/// shared across threads. Individual contained processes may have their own
/// synchronization requirements.
///
/// # Examples
///
/// ```ignore
/// use std::process::Command;
/// use ah_proc_contain::{ProcessContainer, ContainmentTier};
///
/// fn spawn_agent(container: &impl ProcessContainer) -> Result<(), ContainError> {
///     // Check what level of containment we have
///     match container.tier() {
///         ContainmentTier::FullContainment => {
///             println!("Running with full containment guarantees");
///         }
///         ContainmentTier::PartialContainment => {
///             println!("Running with partial containment");
///         }
///         ContainmentTier::ProcessGroupOnly => {
///             println!("Warning: processes may escape containment");
///         }
///     }
///
///     // Spawn a process within the container
///     let mut cmd = Command::new("/usr/bin/agent");
///     cmd.arg("--daemon");
///     let contained = container.spawn(&cmd)?;
///
///     // The contained process can now be managed
///     println!("Container ID: {}", contained.id());
///
///     Ok(())
/// }
/// ```
pub trait ProcessContainer: Send + Sync {
    /// Spawns a process within this container.
    ///
    /// The spawned process and all of its descendants will be contained
    /// within the same containment boundary, allowing them to be managed
    /// as a group.
    ///
    /// # Arguments
    ///
    /// * `cmd` - The command to spawn. The command's environment, working
    ///   directory, and other attributes will be preserved.
    ///
    /// # Returns
    ///
    /// Returns `Ok(Box<dyn ContainedProcess>)` representing the contained
    /// process group, or an `Err(ContainError)` if spawning fails.
    ///
    /// # Errors
    ///
    /// - [`ContainError::SpawnFailed`]: The process could not be spawned.
    /// - [`ContainError::PermissionDenied`]: Insufficient privileges to create
    ///   the container or spawn the process.
    /// - [`ContainError::IoError`]: An I/O error occurred during spawning.
    ///
    /// # Implementation Notes
    ///
    /// Implementors should:
    ///
    /// 1. Create or reuse a containment boundary (cgroup, Job Object, etc.)
    /// 2. Configure the process to be spawned within that boundary
    /// 3. Actually spawn the process
    /// 4. Return a handle to the contained process group
    ///
    /// The spawned process becomes the "initial" process of the container,
    /// but the container should track all descendant processes as well.
    fn spawn(&self, cmd: &Command) -> Result<Box<dyn ContainedProcess>, ContainError>;

    /// Returns the containment tier available for this container.
    ///
    /// The tier indicates what level of process containment guarantees
    /// can be provided by this implementation.
    ///
    /// # Returns
    ///
    /// The [`ContainmentTier`] representing the level of containment.
    ///
    /// # Notes
    ///
    /// The tier is typically determined at container creation time based on:
    /// - Available kernel features (cgroup v2, freezer controller, etc.)
    /// - Process privileges (CAP_SYS_ADMIN, root, etc.)
    /// - Nesting context (running inside another container)
    fn tier(&self) -> ContainmentTier;
}

/// A handle to a contained process or group of processes.
///
/// This trait provides operations for managing all processes within a
/// containment boundary. Operations like `freeze()`, `thaw()`, and `kill()`
/// affect all processes in the container, not just the initial process.
///
/// # Thread Safety
///
/// This trait requires `Send + Sync` to allow the contained process handle
/// to be passed between threads. Operations on the container should be
/// atomic or properly synchronized.
///
/// # Lifecycle
///
/// A contained process has the following lifecycle:
///
/// 1. **Created**: The container is created by [`ProcessContainer::spawn`]
/// 2. **Active**: Processes are running within the container
/// 3. **Frozen** (optional): All processes are suspended via `freeze()`
/// 4. **Terminated**: All processes have been killed or exited
/// 5. **Destroyed**: The container resources have been cleaned up
///
/// Once destroyed, the container cannot be reused.
///
/// # Examples
///
/// ```ignore
/// use std::time::Duration;
/// use ah_proc_contain::{ContainedProcess, ContainError};
///
/// fn graceful_shutdown(contained: &dyn ContainedProcess) -> Result<(), ContainError> {
///     // Try to freeze first (if supported)
///     match contained.freeze() {
///         Ok(()) => println!("Processes frozen"),
///         Err(ContainError::FreezeNotSupported) => {
///             println!("Freeze not supported, continuing with kill");
///         }
///         Err(e) => return Err(e),
///     }
///
///     // Kill all processes
///     contained.kill()?;
///
///     // Wait for all processes to exit
///     let timeout = Duration::from_secs(5);
///     if contained.wait_empty(timeout)? {
///         println!("All processes exited");
///     } else {
///         println!("Timeout waiting for processes to exit");
///     }
///
///     Ok(())
/// }
/// ```
pub trait ContainedProcess: Send + Sync {
    /// Returns the unique identifier for this container.
    ///
    /// The identifier can be used for logging, debugging, and correlating
    /// container operations. The format is implementation-specific:
    ///
    /// - Linux cgroups: The cgroup path
    /// - Windows Job Objects: The job handle or name
    /// - Process groups: The process group ID (PGID)
    ///
    /// # Returns
    ///
    /// A [`ContainerId`] that uniquely identifies this container.
    fn id(&self) -> ContainerId;

    /// Lists all process IDs currently in this container.
    ///
    /// This method enumerates all processes (including the initial process
    /// and all of its descendants) that are currently contained.
    ///
    /// # Returns
    ///
    /// Returns `Ok(Vec<u32>)` containing the PIDs of all contained processes,
    /// or an `Err(ContainError)` if enumeration fails.
    ///
    /// # Errors
    ///
    /// - [`ContainError::ContainerNotFound`]: The container no longer exists.
    /// - [`ContainError::PermissionDenied`]: Cannot read container membership.
    /// - [`ContainError::IoError`]: An I/O error occurred during enumeration.
    ///
    /// # Notes
    ///
    /// - The returned list may be immediately stale due to process creation
    ///   or termination.
    /// - For [`ContainmentTier::FullContainment`], consider using `freeze()`
    ///   before enumeration to get a consistent snapshot.
    /// - The order of PIDs is not guaranteed.
    fn list_pids(&self) -> Result<Vec<u32>, ContainError>;

    /// Freezes all processes in this container.
    ///
    /// Freezing suspends execution of all processes atomically (for full
    /// containment) or as quickly as possible (for partial containment).
    /// Frozen processes remain in memory but do not execute any code.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if all processes were frozen, or an error if
    /// freezing failed or is not supported.
    ///
    /// # Errors
    ///
    /// - [`ContainError::FreezeNotSupported`]: The platform or containment
    ///   tier does not support freezing.
    /// - [`ContainError::PermissionDenied`]: Insufficient privileges.
    /// - [`ContainError::AlreadyDestroyed`]: The container has been destroyed.
    /// - [`ContainError::IoError`]: An I/O error occurred.
    ///
    /// # Platform Notes
    ///
    /// - **Linux cgroup v2**: Uses the cgroup freezer controller.
    /// - **Linux session controller** (`linux::SessionContainedProcess`):
    ///   the session cgroup's freezer when it has one, and otherwise the
    ///   signal stop of its exact process tree ([`Self::pause`]).
    /// - **Windows**: Limited support via Job Object suspend.
    /// - **macOS/BSD**: Not supported; returns `FreezeNotSupported`.
    ///
    /// # See Also
    ///
    /// - [`thaw`](ContainedProcess::thaw): Resumes frozen processes.
    fn freeze(&self) -> Result<(), ContainError>;

    /// Thaws (resumes) all processes in this container.
    ///
    /// This is the inverse of `freeze()`, allowing suspended processes
    /// to resume execution.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if all processes were thawed, or an error if
    /// thawing failed.
    ///
    /// # Errors
    ///
    /// - [`ContainError::FreezeNotSupported`]: The platform does not support
    ///   freeze/thaw operations.
    /// - [`ContainError::PermissionDenied`]: Insufficient privileges.
    /// - [`ContainError::AlreadyDestroyed`]: The container has been destroyed.
    /// - [`ContainError::IoError`]: An I/O error occurred.
    ///
    /// # Notes
    ///
    /// Calling `thaw()` on a container that is not frozen is typically a
    /// no-op and should succeed.
    fn thaw(&self) -> Result<(), ContainError>;

    /// Pause every process of this container and return the mechanism that
    /// did it: the pause contract of Agent Session Supervision §4, "Pausing
    /// and resuming a daemon-launched session".
    ///
    /// The contract every implementation keeps:
    ///
    /// - it uses the first mechanism it can for this container, in the order
    ///   of [`PauseMechanism::ALL`];
    /// - it returns `Ok` only once it has **observed** every process of the
    ///   containment stopped (the kernel reports the cgroup frozen, every
    ///   member reads as stopped, every thread is suspended), within
    ///   `timeout`;
    /// - when no mechanism stops everything (a signal is refused, or not
    ///   every process is observed stopped in time), it undoes what it did
    ///   (thaws, sends `SIGCONT` to what it stopped, resumes what it
    ///   suspended) and returns the error: it never leaves the containment
    ///   half paused and never answers paused while a process runs;
    /// - it touches nothing outside the containment, and a process holding a
    ///   member's recycled PID is not a member.
    ///
    /// The default implementation has no mechanism.
    ///
    /// # Errors
    ///
    /// [`ContainError::FreezeNotSupported`] when the container has no
    /// mechanism at all; otherwise the error of the last mechanism tried
    /// ([`ContainError::PermissionDenied`] for a refused signal,
    /// [`ContainError::Timeout`] when not everything was observed stopped in
    /// time).
    fn pause(&self, timeout: Duration) -> Result<PauseMechanism, ContainError> {
        let _ = timeout;
        Err(ContainError::FreezeNotSupported)
    }

    /// Undo a pause that used `mechanism`, and return only once every
    /// process of the containment is observed running again (no longer
    /// frozen, stopped or suspended), within `timeout`. Resuming what is not
    /// paused succeeds.
    ///
    /// The default implementation has no mechanism.
    ///
    /// # Errors
    ///
    /// [`ContainError::FreezeNotSupported`] for a mechanism this container
    /// does not have; otherwise the error that kept a process paused.
    fn resume(&self, mechanism: PauseMechanism, timeout: Duration) -> Result<(), ContainError> {
        let _ = (mechanism, timeout);
        Err(ContainError::FreezeNotSupported)
    }

    /// Kills all processes in this container.
    ///
    /// This method sends a termination signal to all processes within the
    /// container. The exact signal depends on the platform:
    ///
    /// - **Unix**: Sends SIGKILL to all processes
    /// - **Windows**: Terminates via Job Object
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if the kill signal was sent successfully. Note that
    /// processes may not have exited yet; use [`wait_empty`](ContainedProcess::wait_empty)
    /// to wait for process termination.
    ///
    /// # Errors
    ///
    /// - [`ContainError::PermissionDenied`]: Cannot signal the processes.
    /// - [`ContainError::AlreadyDestroyed`]: The container has been destroyed.
    /// - [`ContainError::IoError`]: An I/O error occurred.
    ///
    /// # Implementation Notes
    ///
    /// For [`ContainmentTier::PartialContainment`] and
    /// [`ContainmentTier::ProcessGroupOnly`], this method may need to
    /// enumerate PIDs and send signals individually, which can race with
    /// `fork()`.
    fn kill(&self) -> Result<(), ContainError>;

    /// Waits for all processes in the container to exit.
    ///
    /// This method blocks until either all processes have exited or the
    /// timeout expires.
    ///
    /// # Arguments
    ///
    /// * `timeout` - The maximum time to wait for processes to exit.
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` if all processes exited within the timeout,
    /// or `Ok(false)` if the timeout expired with processes still running.
    ///
    /// # Errors
    ///
    /// - [`ContainError::ContainerNotFound`]: The container does not exist.
    /// - [`ContainError::AlreadyDestroyed`]: The container has been destroyed.
    /// - [`ContainError::IoError`]: An I/O error occurred while waiting.
    ///
    /// # Notes
    ///
    /// - This method should be called after `kill()` to ensure processes
    ///   have actually terminated.
    /// - The method may poll periodically rather than blocking efficiently,
    ///   depending on the implementation.
    /// - A timeout of `Duration::ZERO` performs a single check without waiting.
    ///
    /// # The contract a supervisor relies on
    ///
    /// Agent Session Supervision §4 step 6 and Task-Resource-Management §8.3
    /// start a replacement only after the stale execution's process tree is
    /// confirmed gone, so `Ok(true)` is that confirmation and must mean all of
    /// this (the shared contract suite, [`crate::contract`], checks it on
    /// every platform):
    ///
    /// - every process this container ever observed as a member, identified
    ///   by its PID **and** its birth identity (start time, creation time),
    ///   no longer exists; a process now holding a member's recycled PID is
    ///   not a member and neither delays nor receives anything;
    /// - the root's exit alone is not enough: a descendant that left the
    ///   root's process group or session while still a member keeps the
    ///   container non-empty;
    /// - a listing that could not be read completely (a hidden `/proc`, an
    ///   unreadable membership file) never confirms anything: the answer is
    ///   then `Ok(false)` until a complete reading shows the tree gone.
    ///
    /// What a container can discover is bounded by its tier: a tier that is
    /// not [`escape-proof`](ContainmentTier::is_escape_proof) cannot see a
    /// descendant that escaped between two observations, and says so in its
    /// own documentation.
    fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that ProcessContainer is object-safe by verifying that a function
    /// accepting `&dyn ProcessContainer` compiles.
    #[allow(dead_code)]
    fn assert_process_container_object_safe(_: &dyn ProcessContainer) {}

    /// Test that ContainedProcess is object-safe by verifying that a function
    /// accepting `&dyn ContainedProcess` compiles.
    #[allow(dead_code)]
    fn assert_contained_process_object_safe(_: &dyn ContainedProcess) {}

    /// Test that the traits require Send + Sync.
    #[allow(dead_code)]
    fn assert_traits_are_send_sync<T: ProcessContainer, U: ContainedProcess>() {
        // This function compiles only if the trait bounds include Send + Sync.
        fn requires_send_sync<V: Send + Sync>() {}
        requires_send_sync::<T>();
        requires_send_sync::<U>();
    }

    /// This test verifies that the traits are object-safe by using trait objects.
    /// The test passes if the code compiles.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_trait_object_safety() {
        // The mere existence of the assert functions above with `&dyn Trait`
        // parameters proves the traits are object-safe. This test just ensures
        // the test module compiles.
    }

    /// Test that Box<dyn ContainedProcess> can be returned from a function.
    /// This is important for the ProcessContainer::spawn return type.
    #[test]
    #[serial_test::parallel(process_state)]
    fn test_boxed_trait_object() {
        // This compiles only if ContainedProcess is object-safe
        fn _accepts_boxed(_: Box<dyn ContainedProcess>) {}

        // This compiles only if ProcessContainer is object-safe
        fn _accepts_process_container(_: Box<dyn ProcessContainer>) {}
    }

    /// The name a pause answers with and a supervisor records in the paused
    /// state (`cgroup-freeze`, `signal-stop`, `job-suspend`) is the same in
    /// [`PauseMechanism::as_str`], in its `Display` form and in its serialized
    /// form, and [`PauseMechanism::from_name`] reads each one back, and
    /// nothing else, so a resume undoes the mechanism the pause used.
    #[test]
    #[serial_test::parallel(process_state)]
    fn a_pause_mechanism_round_trips_through_its_recorded_name() {
        let expected = [
            (PauseMechanism::CgroupFreeze, "cgroup-freeze"),
            (PauseMechanism::SignalStop, "signal-stop"),
            (PauseMechanism::JobSuspend, "job-suspend"),
        ];
        assert_eq!(
            PauseMechanism::ALL.map(PauseMechanism::as_str),
            expected.map(|(_, name)| name),
            "every mechanism, in the order a controller prefers them"
        );
        for (mechanism, name) in expected {
            assert_eq!(mechanism.as_str(), name);
            assert_eq!(mechanism.to_string(), name);
            assert_eq!(
                serde_json::to_string(&mechanism).expect("serialize a mechanism"),
                format!("\"{name}\"")
            );
            assert_eq!(PauseMechanism::from_name(name), Some(mechanism));
        }
        for unknown in ["", "freeze", "Cgroup-Freeze", "signal-stop ", "job_suspend"] {
            assert_eq!(PauseMechanism::from_name(unknown), None, "{unknown:?}");
        }
    }

    /// A containment that has no pause mechanism of its own (the trait's
    /// default) refuses both halves with [`ContainError::FreezeNotSupported`]:
    /// it never answers a pause it did not make, nor a resume of one.
    #[test]
    #[serial_test::parallel(process_state)]
    fn the_default_pause_and_resume_report_that_there_is_no_mechanism() {
        struct NoMechanism;
        impl ContainedProcess for NoMechanism {
            fn id(&self) -> ContainerId {
                ContainerId::new("no-mechanism")
            }
            fn list_pids(&self) -> Result<Vec<u32>, ContainError> {
                Ok(Vec::new())
            }
            fn freeze(&self) -> Result<(), ContainError> {
                Err(ContainError::FreezeNotSupported)
            }
            fn thaw(&self) -> Result<(), ContainError> {
                Err(ContainError::FreezeNotSupported)
            }
            fn kill(&self) -> Result<(), ContainError> {
                Ok(())
            }
            fn wait_empty(&self, _timeout: Duration) -> Result<bool, ContainError> {
                Ok(true)
            }
        }
        let process = NoMechanism;
        assert_eq!(
            process.pause(Duration::from_secs(1)),
            Err(ContainError::FreezeNotSupported)
        );
        for mechanism in PauseMechanism::ALL {
            assert_eq!(
                process.resume(mechanism, Duration::from_secs(1)),
                Err(ContainError::FreezeNotSupported),
                "{mechanism}"
            );
        }
    }
}
