// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workload lifecycle facts on the setup helper's private, close-on-exec pipe.
//! The workload cannot write this channel. Keeping an init alive until its
//! command supervisor has observed and retired descendants prevents PID-1 exit
//! from destroying the evidence before the host can settle its report.

use super::{ChildEnv, ProcessManager, setup_log};
use ah_proc_contain::command_supervisor::{CommandEvent, supervise_command};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt as _;

/// Facts from the trusted helper, never from workload stdout or its files.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum WorkloadObservation {
    /// The command crossed exec successfully.
    Started,
    /// Exec failed before the workload ran.
    NotStarted,
    /// A live process at the command's exit, before retirement signals.
    Survivor {
        /// PID in the workload's PID namespace.
        pid: u32,
        /// Untrusted process name, to be quoted by a consumer.
        name: String,
    },
    /// All survivor observations for this exit have been sent.
    ObservedExit,
}

/// A host-side consumer; never serialized into the helper or workload.
pub type WorkloadObserver = std::sync::Arc<dyn Fn(WorkloadObservation) + Send + Sync>;

impl ProcessManager {
    /// Observe workload exit before PID-namespace teardown. The environment
    /// marker selects workload-owned processes from namespace infrastructure.
    pub fn with_workload_observer(
        mut self,
        marker: (String, String),
        observer: WorkloadObserver,
    ) -> Self {
        self.launch_options.observation_marker = Some(marker);
        self.workload_observer = Some(observer);
        self
    }

    pub(super) fn supervise_workload(&self, args: &[CString], env: &ChildEnv) -> ! {
        // The observer's pipe and memory must not be reachable through /proc by
        // the untrusted child. Exec restores dumpability for the child itself.
        if unsafe { nix::libc::prctl(nix::libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            super::abort_sandbox_setup(format_args!("cannot protect workload observer"));
        }
        // Guard deliberately refuses PID 1. Keep this init as the namespace's
        // lifetime owner, and run the common command supervisor as its child.
        match unsafe { nix::unistd::fork() } {
            Ok(nix::unistd::ForkResult::Parent { child }) => loop {
                match nix::sys::wait::waitpid(child, None) {
                    Ok(nix::sys::wait::WaitStatus::Exited(_, code)) => std::process::exit(code),
                    Ok(nix::sys::wait::WaitStatus::Signaled(_, signal, _)) => {
                        std::process::exit(128 + signal as i32);
                    }
                    Err(nix::errno::Errno::EINTR) => continue,
                    _ => std::process::exit(1),
                }
            },
            Ok(nix::unistd::ForkResult::Child) => {
                let mut command =
                    std::process::Command::new(std::ffi::OsStr::from_bytes(args[0].as_bytes()));
                command
                    .args(args[1..].iter().map(|arg| std::ffi::OsStr::from_bytes(arg.as_bytes())));
                command.env_clear().envs(env.vars.iter().cloned());
                let result = supervise_command(command, |event| match event {
                    CommandEvent::Started => {
                        setup_log::write_observation(&WorkloadObservation::Started)
                    }
                    CommandEvent::NotStarted => {
                        setup_log::write_observation(&WorkloadObservation::NotStarted)
                    }
                    CommandEvent::BeforeTeardown => {
                        if let Some((key, value)) = &self.launch_options.observation_marker {
                            observe_survivors(&format!("{key}={value}"));
                        }
                        setup_log::write_observation(&WorkloadObservation::ObservedExit);
                    }
                });
                std::process::exit(result.map(|exit| exit.code).unwrap_or(1));
            }
            Err(error) => {
                super::abort_sandbox_setup(format_args!("cannot fork workload supervisor: {error}"))
            }
        }
    }
}

fn observe_survivors(marker: &str) {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    let own_exe = std::fs::read_link("/proc/self/exe").ok();
    for entry in entries.filter_map(Result::ok) {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() {
            continue;
        }
        let dir = entry.path();
        if own_exe.is_some() && std::fs::read_link(dir.join("exe")).ok() == own_exe {
            continue;
        }
        let Ok(environ) = std::fs::read(dir.join("environ")) else {
            continue;
        };
        if !environ.split(|byte| *byte == 0).any(|var| var == marker.as_bytes()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else {
            continue;
        };
        if stat.rsplit_once(") ").is_some_and(|(_, tail)| tail.starts_with('Z')) {
            continue;
        }
        let name = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        setup_log::write_observation(&WorkloadObservation::Survivor {
            pid,
            name: name.trim().chars().take(64).collect(),
        });
    }
}
