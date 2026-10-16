// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime-aware hang probes for capturing diagnostic information from
//! specific language runtimes.
//!
//! This module provides functionality for detecting and probing processes
//! running under specific language runtimes (Python, Node.js, JVM) to
//! capture runtime-specific diagnostic information when a process is
//! suspected of being hung or unresponsive.
//!
//! # Architecture
//!
//! The module is organized around the `RuntimeProbe` trait, which defines
//! the interface for detecting and probing specific runtimes:
//!
//! - [`RuntimeProbe`]: Trait for implementing runtime-specific probes
//! - [`RuntimeDiagnostic`]: The captured diagnostic information
//! - [`ProbeError`]: Error types for probe operations
//! - [`RuntimeProbeRegistry`]: Registry for managing multiple probes
//!
//! # Supported Runtimes
//!
//! - **Python**: Uses faulthandler (SIGUSR1) to capture tracebacks
//! - **Node.js**: Uses diagnostic reports (SIGUSR2) for detailed process info
//! - **JVM**: Uses jcmd to capture thread dumps
//!
//! # Usage
//!
//! ```ignore
//! use ah_hang_diag::runtime::{RuntimeProbeRegistry, RuntimeProbe};
//! use std::time::Duration;
//!
//! // Create a registry with all default probes
//! let registry = RuntimeProbeRegistry::with_defaults();
//!
//! // Detect which runtime a process is using
//! if let Some(probe) = registry.detect(&process_info) {
//!     println!("Detected runtime: {}", probe.name());
//!
//!     // Capture diagnostics
//!     match probe.capture(process_info.pid, Duration::from_secs(5)) {
//!         Ok(diagnostic) => {
//!             println!("Captured {} diagnostic", diagnostic.diagnostic_type.description());
//!         }
//!         Err(e) => {
//!             eprintln!("Probe failed: {}", e);
//!         }
//!     }
//! }
//! ```
//!
//! # Platform Support
//!
//! Signal-based probes (Python, Node.js) are only available on Unix systems.
//! The JVM probe uses the `jcmd` utility which may work on multiple platforms
//! but requires the JDK to be installed.

pub mod error;
pub mod jvm;
pub mod nodejs;
pub mod probe;
pub mod python;

// Re-export commonly used types
pub use error::ProbeError;
pub use jvm::JvmProbe;
pub use nodejs::NodeJsProbe;
pub use probe::{DiagnosticType, RuntimeDiagnostic, RuntimeProbe};
pub use python::PythonProbe;

use ah_proc_inspect::ProcessInfo;
use std::time::Duration;

/// A registry of runtime probes for detecting and capturing diagnostics
/// from various language runtimes.
///
/// The registry maintains a collection of `RuntimeProbe` implementations
/// and provides methods for detecting which probe applies to a given
/// process and for capturing diagnostics.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::runtime::{RuntimeProbeRegistry, PythonProbe};
///
/// // Create a registry with default probes
/// let registry = RuntimeProbeRegistry::with_defaults();
///
/// // Or create an empty registry and add custom probes
/// let mut registry = RuntimeProbeRegistry::new();
/// registry.register(Box::new(PythonProbe::new()));
/// ```
#[derive(Default)]
pub struct RuntimeProbeRegistry {
    /// The registered probes, in order of registration.
    /// Detection stops at the first matching probe.
    probes: Vec<Box<dyn RuntimeProbe>>,
}

impl RuntimeProbeRegistry {
    /// Creates a new empty registry with no probes.
    pub fn new() -> Self {
        Self { probes: Vec::new() }
    }

    /// Creates a new registry with all default probes registered.
    ///
    /// The default probes are registered in this order:
    /// 1. PythonProbe
    /// 2. NodeJsProbe
    /// 3. JvmProbe
    ///
    /// Detection checks probes in registration order and returns the
    /// first match, so more specific probes should be registered first
    /// if needed.
    pub fn with_defaults() -> Self {
        let mut registry = Self::new();
        registry.register(Box::new(PythonProbe::new()));
        registry.register(Box::new(NodeJsProbe::new()));
        registry.register(Box::new(JvmProbe::new()));
        registry
    }

    /// Registers a new probe with the registry.
    ///
    /// Probes are checked in registration order during detection.
    pub fn register(&mut self, probe: Box<dyn RuntimeProbe>) {
        self.probes.push(probe);
    }

    /// Returns the number of registered probes.
    pub fn len(&self) -> usize {
        self.probes.len()
    }

    /// Returns true if no probes are registered.
    pub fn is_empty(&self) -> bool {
        self.probes.is_empty()
    }

    /// Returns an iterator over the registered probe names.
    pub fn probe_names(&self) -> impl Iterator<Item = &str> {
        self.probes.iter().map(|p| p.name())
    }

    /// Detects which probe applies to the given process.
    ///
    /// Returns a reference to the first matching probe, or `None` if
    /// no probe matches the process.
    ///
    /// # Arguments
    ///
    /// * `process` - Information about the process to check
    ///
    /// # Returns
    ///
    /// A reference to the matching probe, or `None` if no probe matches.
    pub fn detect(&self, process: &ProcessInfo) -> Option<&dyn RuntimeProbe> {
        self.probes.iter().find(|probe| probe.detect(process)).map(|p| p.as_ref())
    }

    /// Captures diagnostics from all applicable probes.
    ///
    /// This method runs all probes that match the given process and
    /// returns the results. This is useful when a process might match
    /// multiple probes (e.g., a Python process running under pypy
    /// might be detected by both a generic python probe and a pypy
    /// probe).
    ///
    /// Note: In most cases, `detect()` followed by a single `capture()`
    /// is preferred. Use this method when you want diagnostics from
    /// multiple sources.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to probe
    /// * `process` - Information about the process
    /// * `timeout` - Maximum time per probe operation
    ///
    /// # Returns
    ///
    /// A vector of results from all matching probes.
    /// The probes that apply to `process` **and** are safe to run on it
    /// unattended ([`RuntimeProbe::capture_is_safe`]).
    pub fn safe_probes_for<'a>(
        &'a self,
        process: &'a ProcessInfo,
    ) -> impl Iterator<Item = &'a dyn RuntimeProbe> + 'a {
        self.probes
            .iter()
            .filter(move |probe| probe.detect(process) && probe.capture_is_safe(process))
            .map(|probe| probe.as_ref())
    }

    pub fn capture_all(
        &self,
        pid: u32,
        process: &ProcessInfo,
        timeout: Duration,
    ) -> Vec<Result<RuntimeDiagnostic, ProbeError>> {
        self.probes
            .iter()
            .filter(|probe| probe.detect(process))
            .map(|probe| probe.capture(pid, timeout))
            .collect()
    }
}

impl std::fmt::Debug for RuntimeProbeRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeProbeRegistry")
            .field("probes", &self.probe_names().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Creates a mock ProcessInfo for testing.
    fn mock_process(pid: u32, exe: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid: 1,
            exe: PathBuf::from(exe),
            cmdline: vec![exe.to_string()],
            state: ah_proc_inspect::ProcessState::Running,
            cpu_percent: 0.0,
            rss_bytes: 0,
            start_time: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn test_registry_new() {
        let registry = RuntimeProbeRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_registry_with_defaults() {
        let registry = RuntimeProbeRegistry::with_defaults();
        assert!(!registry.is_empty());
        assert_eq!(registry.len(), 3);

        let names: Vec<_> = registry.probe_names().collect();
        assert!(names.contains(&"python"));
        assert!(names.contains(&"node"));
        assert!(names.contains(&"jvm"));
    }

    #[test]
    fn test_registry_register() {
        let mut registry = RuntimeProbeRegistry::new();
        assert_eq!(registry.len(), 0);

        registry.register(Box::new(PythonProbe::new()));
        assert_eq!(registry.len(), 1);

        registry.register(Box::new(NodeJsProbe::new()));
        assert_eq!(registry.len(), 2);
    }

    #[test]
    fn test_registry_detect_python() {
        let registry = RuntimeProbeRegistry::with_defaults();

        let process = mock_process(1234, "/usr/bin/python3");
        let probe = registry.detect(&process);

        assert!(probe.is_some());
        let probe = probe.map(|p| p.name());
        assert_eq!(probe, Some("python"));
    }

    #[test]
    fn test_registry_detect_node() {
        let registry = RuntimeProbeRegistry::with_defaults();

        let process = mock_process(5678, "/usr/bin/node");
        let probe = registry.detect(&process);

        assert!(probe.is_some());
        let probe = probe.map(|p| p.name());
        assert_eq!(probe, Some("node"));
    }

    #[test]
    fn test_registry_detect_jvm() {
        let registry = RuntimeProbeRegistry::with_defaults();

        let process = mock_process(9999, "/usr/bin/java");
        let probe = registry.detect(&process);

        assert!(probe.is_some());
        let probe = probe.map(|p| p.name());
        assert_eq!(probe, Some("jvm"));
    }

    #[test]
    fn test_registry_detect_unknown() {
        let registry = RuntimeProbeRegistry::with_defaults();

        let process = mock_process(1111, "/usr/bin/bash");
        let probe = registry.detect(&process);

        assert!(probe.is_none());
    }

    #[test]
    fn test_registry_debug() {
        let registry = RuntimeProbeRegistry::with_defaults();
        let debug_str = format!("{:?}", registry);

        assert!(debug_str.contains("RuntimeProbeRegistry"));
        assert!(debug_str.contains("python"));
        assert!(debug_str.contains("node"));
        assert!(debug_str.contains("jvm"));
    }

    #[test]
    fn test_registry_default() {
        let registry = RuntimeProbeRegistry::default();
        assert!(registry.is_empty());
    }

    #[test]
    fn test_diagnostic_serialization_roundtrip() {
        let diag = RuntimeDiagnostic::new(
            "python",
            1234,
            DiagnosticType::Traceback,
            "Thread 1 (most recent call first):\n  File \"test.py\", line 10, in main\n    time.sleep(100)",
        );

        // Serialize to JSON
        let json = serde_json::to_string(&diag);
        assert!(json.is_ok(), "Failed to serialize RuntimeDiagnostic");

        let json_str = match json {
            Ok(s) => s,
            Err(e) => panic!("Serialization failed: {}", e),
        };

        // Deserialize back
        let restored: Result<RuntimeDiagnostic, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok(), "Failed to deserialize RuntimeDiagnostic");

        if let Ok(restored) = restored {
            assert_eq!(restored.runtime, diag.runtime);
            assert_eq!(restored.pid, diag.pid);
            assert_eq!(restored.diagnostic_type, diag.diagnostic_type);
            assert_eq!(restored.content, diag.content);
            assert_eq!(restored.timed_out, diag.timed_out);
        }
    }
}
