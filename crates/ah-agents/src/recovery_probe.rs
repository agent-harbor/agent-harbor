// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capability probe of Agent Session Supervision §6 and SS-7
//! (`specs/Agent-Session-Supervision.md`): what the actual binary or backend
//! a launch would run reports, as the recovery capability registry selects
//! from it ([`ah_recovery_capability::Registry::select_software`]).
//!
//! A probe reads, it does not decide. It returns a
//! [`ProbeOutcome`]: the exact version output and the `sha256:` digest of the
//! resolved executable, or why neither could be read. Whether that outcome
//! admits the registry entry (digest well-formed, version readable and inside
//! the tested range) is the registry's decision alone.
//!
//! Nothing here is a second prober:
//!
//! - a native CLI resolves exactly as its launch does
//!   ([`crate::binary_resolver::launch_resolution`],
//!   [`crate::binary_resolver::resolve_launch_executable`]), from the
//!   environment the launch hands the agent ([`LaunchEnvironment`]);
//! - its version command runs through the bounded, group-killing probe every
//!   `--version` call in this crate uses
//!   ([`crate::installed_version::bounded_probe_output`]), node-wrapped like
//!   the launch ([`crate::binary_resolver::agent_command`]);
//! - an ACP adapter is probed by the ACP `initialize` handshake the session
//!   itself performs ([`crate::agent_init::spawn_and_initialize`]), whose
//!   negotiated capabilities are read by
//!   [`crate::agent_init::AcpAgentCapabilities`]. ACP `initialize`:
//!   <https://agentclientprotocol.com/protocol/initialization>.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use ah_proc_contain::bounded_output::BoundedOutputError;
use ah_recovery_capability::{Backend, ProbeOutcome, ProbeSpec};
use sha2::{Digest as _, Sha256};

use crate::binary_resolver::{agent_command, launch_resolution, resolve_launch_executable};
use crate::installed_version::{VERSION_PROBE_TIMEOUT, bounded_probe_output};

/// How long an ACP adapter may take to answer `initialize`. An npm-launched
/// adapter starts node and loads its package first, which takes longer than
/// a `--version` answer.
pub const ACP_NEGOTIATION_TIMEOUT: Duration = Duration::from_secs(30);

/// The most version output kept in a [`ProbeOutcome`]. A version answer is a
/// line; more is noise that would only make a refusal message unreadable.
const VERSION_OUTPUT_LIMIT: usize = 1024;

/// The environment a launch hands its agent, relative to this process's own:
/// the variables it sets (a later pair wins) and those it removes. The probe
/// resolves and runs the binary in that environment, so it probes what the
/// launch will run, not what this process would.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnvironment {
    /// Variables the launch sets.
    pub set: Vec<(String, String)>,
    /// Variables the launch removes from the inherited environment.
    pub removed: Vec<String>,
}

impl LaunchEnvironment {
    /// The value `name` has in the launch.
    pub fn var(&self, name: &str) -> Option<OsString> {
        if let Some((_, value)) = self.set.iter().rev().find(|(key, _)| key == name) {
            return Some(OsString::from(value));
        }
        if self.removed.iter().any(|key| key == name) {
            return None;
        }
        std::env::var_os(name)
    }

    fn apply(&self, command: &mut tokio::process::Command) {
        for name in &self.removed {
            command.env_remove(name);
        }
        command.envs(self.set.iter().map(|(key, value)| (key, value)));
    }
}

/// Probe `software` through `backend` as `spec` declares, for a launch with
/// `environment`. `acp_command` is the adapter an ACP launch runs; an ACP
/// probe without one fails.
pub async fn probe(
    software: AgentSoftware,
    backend: Backend,
    spec: &ProbeSpec,
    environment: &LaunchEnvironment,
    acp_command: Option<&AcpLaunchCommand>,
) -> ProbeOutcome {
    match (backend, spec) {
        (_, ProbeSpec::Undeclared { reason }) => failed(format!("no probe is declared: {reason}")),
        (Backend::AcpAdapter, ProbeSpec::ProtocolNegotiation { .. }) => match acp_command {
            Some(command) => {
                probe_acp_adapter(command, spec, environment, ACP_NEGOTIATION_TIMEOUT).await
            }
            None => failed("an ACP probe needs the adapter's launch command".to_string()),
        },
        (_, ProbeSpec::VersionCommand { .. }) => {
            probe_native_cli(software, spec, environment, VERSION_PROBE_TIMEOUT).await
        }
        (backend, ProbeSpec::ProtocolNegotiation { .. }) => failed(format!(
            "a protocol negotiation probe is not defined for the {backend} backend"
        )),
    }
}

/// The executable a native-CLI launch of `software` with `environment` runs:
/// the agent's own resolution ([`launch_resolution`]: its override variable,
/// the user's preferred directories, `PATH`), read in the launch's
/// environment. `None` for an agent not launched from a local executable or
/// one that resolves nothing. [`probe_native_cli`] probes exactly this file,
/// and an adapter that records the agent executable a launch ran
/// (`specs/Live-Upgrades.md` § Which Binaries a Restart Uses, "Recorded agent
/// executable") records it.
pub fn launch_executable(
    software: AgentSoftware,
    environment: &LaunchEnvironment,
) -> Option<PathBuf> {
    let resolution = launch_resolution(software)?;
    resolve_launch_executable(
        &resolution,
        environment.var(resolution.override_env_var),
        environment.var("HOME").map(PathBuf::from),
        environment.var("PATH"),
    )
}

/// The variable a launch of `software` reads its executable from before any
/// other lookup ([`launch_resolution`]'s override), or `None` for an agent
/// not launched from a local executable. A relaunch that must run the
/// recorded agent executable sets it to that executable's path.
pub fn launch_executable_override_variable(software: AgentSoftware) -> Option<&'static str> {
    launch_resolution(software).map(|resolution| resolution.override_env_var)
}

/// Probe a native CLI with its declared version command: resolve the
/// executable its launch would run, digest it, run the command bounded by
/// `timeout`, and return the exact output.
pub async fn probe_native_cli(
    software: AgentSoftware,
    spec: &ProbeSpec,
    environment: &LaunchEnvironment,
    timeout: Duration,
) -> ProbeOutcome {
    let ProbeSpec::VersionCommand {
        program,
        version_args,
    } = spec
    else {
        return failed(format!("{spec:?} is not a version command"));
    };
    let Some(resolution) = launch_resolution(software) else {
        return failed(format!(
            "{software:?} is not launched from a local executable"
        ));
    };
    // The registry names the program its recipes run; the launch resolves its
    // own. They must be the same binary, or the probe would vouch for a
    // program the launch does not start.
    if resolution.binary != program {
        return failed(format!(
            "the probe runs `{program}` but the launch resolves `{}`",
            resolution.binary
        ));
    }
    let Some(executable) = launch_executable(software, environment) else {
        return failed(format!("`{program}` was not found for the launch"));
    };
    // A `zcode` that is the ZCode desktop app opens its GUI for any argument,
    // `--version` included (`crate::zcode_probe`): it is refused unrun, and
    // the declared arguments must be exactly the guarded probe's.
    if software == AgentSoftware::Zcode {
        if version_args
            .iter()
            .map(String::as_str)
            .ne(crate::zcode_probe::ZCODE_VERSION_PROBE_ARGS.iter().copied())
        {
            return failed(format!(
                "the ZCode probe may run only `zcode {}`, not `zcode {}`",
                crate::zcode_probe::ZCODE_VERSION_PROBE_ARGS.join(" "),
                version_args.join(" ")
            ));
        }
        if let Err(reason) = crate::zcode_probe::check_probe_target(&executable) {
            return failed(reason);
        }
    }
    // A `cursor-agent` that does not answer as Cursor CLI is refused before the probe
    // hands it the launch's environment (`crate::cursor_identity`).
    if software == AgentSoftware::CursorCli {
        let context = crate::cursor_identity::ProbeContext::default();
        if let Err(error) = crate::cursor_identity::ensure_program_is_cursor_cli(
            &executable.to_string_lossy(),
            &context,
        )
        .await
        {
            return failed(error.to_string());
        }
    }
    let executable_digest = match executable_digest(&executable).await {
        Ok(digest) => digest,
        Err(error) => return failed(error),
    };

    let mut command = agent_command(&executable.to_string_lossy());
    command.args(version_args);
    environment.apply(&mut command);
    let output = match bounded_probe_output(command, timeout).await {
        Ok(output) => output,
        Err(BoundedOutputError::TimedOut(limit)) => {
            return failed(format!(
                "`{} {}` did not answer within {}s",
                executable.display(),
                version_args.join(" "),
                limit.as_secs_f64()
            ));
        }
        Err(BoundedOutputError::Spawn(error) | BoundedOutputError::Wait(error)) => {
            return failed(format!("cannot run `{}`: {error}", executable.display()));
        }
        // A version probe sets no output limit; answered all the same.
        Err(error @ BoundedOutputError::OutputTooLarge(_)) => {
            return failed(format!("`{}`: {error}", executable.display()));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return failed(format!(
            "`{} {}` failed ({}): {}",
            executable.display(),
            version_args.join(" "),
            output.status,
            bounded(&format!("{stdout}{stderr}"))
        ));
    }
    // Some wrappers print their version on stderr; the output is the stream
    // that carries one, stdout first.
    let version_output = if stdout.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    ProbeOutcome::Succeeded {
        version_output: bounded(version_output),
        executable_digest,
    }
}

/// Probe an ACP adapter by the `initialize` handshake: the adapter must
/// negotiate every capability `spec` requires, and its version output is the
/// `agentInfo` it declares (`<name> <version>`). The adapter is killed, with
/// its process group, as soon as the answer is read.
pub async fn probe_acp_adapter(
    command: &AcpLaunchCommand,
    spec: &ProbeSpec,
    environment: &LaunchEnvironment,
    timeout: Duration,
) -> ProbeOutcome {
    let ProbeSpec::ProtocolNegotiation {
        required_capabilities,
    } = spec
    else {
        return failed(format!("{spec:?} is not a protocol negotiation"));
    };
    let executable = if command.binary.components().count() > 1 {
        command.binary.clone()
    } else {
        match which::which_in(
            &command.binary,
            environment.var("PATH"),
            std::env::current_dir().unwrap_or_default(),
        ) {
            Ok(path) => path,
            Err(_) => {
                return failed(format!(
                    "the ACP adapter `{}` was not found for the launch",
                    command.binary.display()
                ));
            }
        }
    };
    let executable_digest = match executable_digest(&executable).await {
        Ok(digest) => digest,
        Err(error) => return failed(error),
    };
    let config = crate::agent_init::AgentInitConfig::new()
        .env_vars(environment.set.clone())
        .env_remove(environment.removed.clone());
    let initialized = match tokio::time::timeout(
        timeout,
        crate::agent_init::spawn_and_initialize(command, &config),
    )
    .await
    {
        Ok(Ok(initialized)) => initialized,
        Ok(Err(error)) => return failed(format!("ACP initialize failed: {error:#}")),
        Err(_) => {
            return failed(format!(
                "the ACP adapter did not answer initialize within {}s",
                timeout.as_secs_f64()
            ));
        }
    };
    let response = initialized.init_response.clone();
    let capabilities = initialized.agent_capabilities.clone();
    retire(initialized).await;

    for required in required_capabilities {
        let negotiated = match required.as_str() {
            "loadSession" => capabilities.load_session,
            other => {
                capabilities.raw.as_ref().and_then(|raw| raw.get(other)).is_some_and(|value| {
                    !value.is_null() && value != &serde_json::Value::Bool(false)
                })
            }
        };
        if !negotiated {
            return failed(format!(
                "the ACP adapter did not negotiate the required capability {required}"
            ));
        }
    }
    let info = response.get("result").and_then(|result| result.get("agentInfo"));
    let field = |name: &str| {
        info.and_then(|info| info.get(name))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    ProbeOutcome::Succeeded {
        version_output: bounded(format!("{} {}", field("name"), field("version")).trim()),
        executable_digest,
    }
}

/// Kill a probed adapter and its process group, and reap it.
async fn retire(mut initialized: crate::agent_init::AgentInitResult) {
    #[cfg(unix)]
    {
        let group = initialized.process_group.group_id();
        if group > 1 {
            // SAFETY: kill(2) on the process group `spawn_and_initialize`
            // created for this adapter; ESRCH (already gone) is harmless.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
    let _ = initialized.child.start_kill();
    let _ = initialized.child.wait().await;
}

/// `sha256:<hex>` of the file `executable` resolves to (symbolic links
/// followed), read on a blocking thread: an agent binary is hundreds of
/// megabytes.
pub async fn executable_digest(executable: &Path) -> Result<String, String> {
    let path = executable.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let resolved = std::fs::canonicalize(&path)
            .map_err(|error| format!("cannot resolve `{}`: {error}", path.display()))?;
        let mut file = std::fs::File::open(&resolved)
            .map_err(|error| format!("cannot read `{}`: {error}", resolved.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; 1 << 20];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("cannot read `{}`: {error}", resolved.display()))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
    })
    .await
    .map_err(|error| format!("the executable digest task failed: {error}"))?
}

fn failed(reason: String) -> ProbeOutcome {
    ProbeOutcome::Failed {
        reason: bounded(&reason),
    }
}

fn bounded(text: &str) -> String {
    if text.len() <= VERSION_OUTPUT_LIMIT {
        return text.to_string();
    }
    let mut end = VERSION_OUTPUT_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The probe against real executables. Stand-in executables (shell scripts
/// printing a fixed answer) are used where the contract needs an answer no
/// installed agent gives on demand: a non-zero exit, a hang, an output with
/// no version. They are real processes run through the production
/// resolution and bounded runner; nothing is mocked. The installed Claude
/// Code and `goose acp` of the development shell are probed for real.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_recovery_capability::registry;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        ah_test_process_tree::write_executable(&path, format!("#!/bin/sh\n{body}\n"))
            .expect("write the stand-in executable");
        path
    }

    fn sha256_of(path: &Path) -> String {
        let bytes = std::fs::read(std::fs::canonicalize(path).expect("canonical")).expect("read");
        format!("sha256:{}", hex::encode(Sha256::digest(&bytes)))
    }

    /// A launch environment whose Claude Code is `binary`: the override,
    /// which a launch takes before any user-local install or `PATH` entry,
    /// names it. `PATH` is inherited so the stand-in finds its shell tools.
    fn claude_launch(home: &Path, binary: &Path) -> LaunchEnvironment {
        LaunchEnvironment {
            set: vec![
                ("AH_CLAUDE_BINARY".to_string(), binary.display().to_string()),
                ("HOME".to_string(), home.display().to_string()),
            ],
            removed: Vec::new(),
        }
    }

    fn claude_spec() -> &'static ProbeSpec {
        &registry()
            .classification(AgentSoftware::Claude, Backend::NativeCli)
            .expect("claude entry")
            .probe
    }

    #[tokio::test]
    async fn the_probe_reports_exact_output_and_the_resolved_files_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = script(dir.path(), "claude-real", "echo '2.1.312 (Claude Code)'");
        // The launch names a symbolic link; the digest is of the file it
        // resolves to.
        let link = dir.path().join("claude");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let outcome = probe(
            AgentSoftware::Claude,
            Backend::NativeCli,
            claude_spec(),
            &claude_launch(dir.path(), &link),
            None,
        )
        .await;
        assert_eq!(
            outcome,
            ProbeOutcome::Succeeded {
                version_output: "2.1.312 (Claude Code)".to_string(),
                executable_digest: sha256_of(&target),
            }
        );
        // The registry selects from it exactly as admission does.
        let selection = registry()
            .select_software(AgentSoftware::Claude, Backend::NativeCli, &outcome)
            .expect("an in-range probe selects the entry");
        assert_eq!(selection.version.to_string(), "2.1.312");
    }

    /// A `cursor-agent` that answers as another program is refused before
    /// the probe runs it with the launch's environment, which carries the
    /// launch's Cursor key.
    #[tokio::test]
    async fn the_cursor_probe_refuses_a_program_that_does_not_answer_as_cursor_cli() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("invocations.log");
        let program = script(
            dir.path(),
            "cursor-agent",
            &format!(
                "printf '%s key=%s\\n' \"$*\" \"${{CURSOR_API_KEY:-}}\" >> '{}'\n\
                 echo 'grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]'",
                log.display()
            ),
        );
        let spec = &registry()
            .classification(AgentSoftware::CursorCli, Backend::NativeCli)
            .expect("cursor entry")
            .probe;
        let outcome = probe_native_cli(
            AgentSoftware::CursorCli,
            spec,
            &LaunchEnvironment {
                set: vec![
                    (
                        "AH_CURSOR_BINARY".to_string(),
                        program.display().to_string(),
                    ),
                    ("HOME".to_string(), dir.path().display().to_string()),
                    (
                        "CURSOR_API_KEY".to_string(),
                        "fake-launch-cursor-key".to_string(),
                    ),
                ],
                removed: Vec::new(),
            },
            VERSION_PROBE_TIMEOUT,
        )
        .await;
        match &outcome {
            ProbeOutcome::Failed { reason } => {
                assert!(reason.contains("does not answer as Cursor CLI"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !seen.is_empty(),
            "the program was never asked for its version"
        );
        assert!(
            seen.lines().all(|line| line == "--version key="),
            "the program got more than the version probe: {seen}"
        );
    }

    #[tokio::test]
    async fn the_probe_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let failing = script(
            dir.path(),
            "claude-failing",
            "echo 'broken install' >&2; exit 3",
        );
        let hanging = script(dir.path(), "claude-hanging", "sleep 30");

        let fails = |outcome: &ProbeOutcome, needle: &str| match outcome {
            ProbeOutcome::Failed { reason } => assert!(reason.contains(needle), "{reason}"),
            other => panic!("expected a failure naming {needle:?}, got {other:?}"),
        };
        let failed_run = probe_native_cli(
            AgentSoftware::Claude,
            claude_spec(),
            &claude_launch(dir.path(), &failing),
            VERSION_PROBE_TIMEOUT,
        )
        .await;
        fails(&failed_run, "broken install");
        let hung = probe_native_cli(
            AgentSoftware::Claude,
            claude_spec(),
            &claude_launch(dir.path(), &hanging),
            Duration::from_millis(500),
        )
        .await;
        fails(&hung, "did not answer");
        // No override, an empty HOME and a PATH without the program.
        let absent = probe_native_cli(
            AgentSoftware::Claude,
            claude_spec(),
            &LaunchEnvironment {
                set: vec![
                    ("HOME".to_string(), dir.path().display().to_string()),
                    (
                        "PATH".to_string(),
                        dir.path().join("empty").display().to_string(),
                    ),
                ],
                removed: vec!["AH_CLAUDE_BINARY".to_string()],
            },
            VERSION_PROBE_TIMEOUT,
        )
        .await;
        fails(&absent, "not found");
        // The registry's program must be what the launch resolves.
        let mismatch = probe_native_cli(
            AgentSoftware::Claude,
            &ProbeSpec::VersionCommand {
                program: "codex".to_string(),
                version_args: vec!["--version".to_string()],
            },
            &claude_launch(dir.path(), &failing),
            VERSION_PROBE_TIMEOUT,
        )
        .await;
        fails(&mismatch, "launch resolves `claude`");
        // A software with no local executable, and an undeclared probe.
        let cloud = probe(
            AgentSoftware::CloudCursor,
            Backend::Cloud,
            &registry()
                .classification(AgentSoftware::CloudCursor, Backend::Cloud)
                .expect("cloud entry")
                .probe,
            &LaunchEnvironment::default(),
            None,
        )
        .await;
        fails(&cloud, "no probe is declared");
        let acp_without_command = probe(
            AgentSoftware::Goose,
            Backend::AcpAdapter,
            &ProbeSpec::ProtocolNegotiation {
                required_capabilities: vec!["loadSession".to_string()],
            },
            &LaunchEnvironment::default(),
            None,
        )
        .await;
        fails(&acp_without_command, "launch command");
    }

    /// Every native entry's probe runs the program its launch resolves, so a
    /// probe can never vouch for another binary.
    #[test]
    fn every_native_probe_names_the_launched_program() {
        for entry in registry().entries() {
            if let ProbeSpec::VersionCommand { program, .. } = &entry.probe {
                let resolution = launch_resolution(entry.key.software)
                    .unwrap_or_else(|| panic!("{} has a version probe but no launch", entry.key));
                assert_eq!(&resolution.binary, program, "{}", entry.key);
            }
        }
    }

    /// The development shell's Claude Code, probed as a launch with this
    /// process's environment resolves it: the output is the binary's own and
    /// agrees with `installed_version`, and the digest is the resolved file's.
    #[tokio::test]
    async fn the_installed_claude_code_is_probed_for_real() {
        let resolution = launch_resolution(AgentSoftware::Claude).expect("claude launches");
        let environment = LaunchEnvironment::default();
        let executable = resolve_launch_executable(
            &resolution,
            environment.var(resolution.override_env_var),
            environment.var("HOME").map(PathBuf::from),
            environment.var("PATH"),
        )
        .expect("the development shell provides Claude Code");
        let outcome = probe(
            AgentSoftware::Claude,
            Backend::NativeCli,
            claude_spec(),
            &environment,
            None,
        )
        .await;
        let ProbeOutcome::Succeeded {
            version_output,
            executable_digest,
        } = outcome
        else {
            panic!("the installed Claude Code was not probed: {outcome:?}");
        };
        let expected = crate::installed_version::version_of(&executable, VERSION_PROBE_TIMEOUT)
            .await
            .expect("installed_version reads the same binary");
        assert_eq!(
            ah_domain_types::agent_version::parse_agent_version(&version_output)
                .map(|version| version.to_string()),
            Some(expected)
        );
        assert_eq!(executable_digest, sha256_of(&executable));
    }

    /// A real ACP adapter (`goose acp` of the development shell, which needs
    /// no provider to answer `initialize`) negotiates `loadSession`; a
    /// capability it does not negotiate fails the probe.
    #[tokio::test]
    async fn a_real_acp_adapter_is_probed_by_negotiation() {
        let home = tempfile::tempdir().expect("tempdir");
        let goose = which::which("goose").expect("the development shell provides goose");
        let command = AcpLaunchCommand {
            binary: goose.clone(),
            args: vec!["acp".to_string()],
        };
        let environment = LaunchEnvironment {
            set: vec![
                ("HOME".to_string(), home.path().display().to_string()),
                (
                    "XDG_CONFIG_HOME".to_string(),
                    home.path().join(".config").display().to_string(),
                ),
            ],
            removed: Vec::new(),
        };
        let spec = registry()
            .classification(AgentSoftware::Goose, Backend::AcpAdapter)
            .expect("goose acp entry")
            .probe
            .clone();
        let outcome = probe(
            AgentSoftware::Goose,
            Backend::AcpAdapter,
            &spec,
            &environment,
            Some(&command),
        )
        .await;
        let ProbeOutcome::Succeeded {
            version_output,
            executable_digest,
        } = &outcome
        else {
            panic!("goose acp was not probed: {outcome:?}");
        };
        assert!(version_output.starts_with("goose "), "{version_output}");
        assert!(
            ah_domain_types::agent_version::parse_agent_version(version_output).is_some(),
            "{version_output}"
        );
        assert_eq!(executable_digest, &sha256_of(&goose));
        // The ACP entry has no tested range, so selection still refuses it.
        assert!(matches!(
            registry().select_software(AgentSoftware::Goose, Backend::AcpAdapter, &outcome),
            Err(ah_recovery_capability::Refusal::NoTestedVersionRange { .. })
        ));

        let unnegotiated = probe_acp_adapter(
            &command,
            &ProbeSpec::ProtocolNegotiation {
                required_capabilities: vec!["noSuchCapability".to_string()],
            },
            &environment,
            ACP_NEGOTIATION_TIMEOUT,
        )
        .await;
        assert!(
            matches!(&unnegotiated, ProbeOutcome::Failed { reason } if reason.contains("noSuchCapability")),
            "{unnegotiated:?}"
        );
    }

    /// SS-7 and SS-9 for an ACP adapter that does not negotiate the
    /// capability its entry requires: the repository's own ACP agent
    /// (`crates/mock-agent`, the product test harness's scripted ACP agent,
    /// not a stand-in for a third-party service) is probed by the real
    /// `initialize` handshake with `loadSession` advertised and withheld. The
    /// withheld capability fails the probe, and the registry's selection
    /// turns that into its typed `probe_failed` refusal naming the
    /// capability, so the session is never loaded through an adapter that
    /// cannot load it. The advertised one passes the negotiation.
    #[tokio::test]
    async fn an_acp_adapter_without_load_session_is_refused() {
        let mock_agent = ah_test_paths::require_executable("mock-agent");
        let scenario = ah_test_paths::workspace_root()
            .join("tests")
            .join("scenarios")
            .join("session")
            .join("prompt_turn_basic.yaml");
        let entry = registry()
            .classification(AgentSoftware::Acp, Backend::AcpAdapter)
            .expect("the generic ACP adapter entry");
        assert_eq!(
            entry.probe,
            ProbeSpec::ProtocolNegotiation {
                required_capabilities: vec!["loadSession".to_string()],
            },
            "the ACP entry requires loadSession"
        );
        let command = |load_session: bool| AcpLaunchCommand {
            binary: mock_agent.clone(),
            args: vec![
                "--scenario".to_string(),
                scenario.display().to_string(),
                format!("--load-session={load_session}"),
                "--grace-period-ms=0".to_string(),
            ],
        };
        let home = tempfile::tempdir().expect("tempdir");
        let environment = LaunchEnvironment {
            set: vec![("HOME".to_string(), home.path().display().to_string())],
            removed: Vec::new(),
        };

        let withheld = probe(
            AgentSoftware::Acp,
            Backend::AcpAdapter,
            &entry.probe,
            &environment,
            Some(&command(false)),
        )
        .await;
        assert!(
            matches!(&withheld, ProbeOutcome::Failed { reason } if reason.contains("loadSession")),
            "{withheld:?}"
        );
        let refusal = registry()
            .select_software(AgentSoftware::Acp, Backend::AcpAdapter, &withheld)
            .expect_err("an adapter without loadSession is refused");
        assert!(
            matches!(&refusal, ah_recovery_capability::Refusal::ProbeFailed { reason }
                if reason.contains("did not negotiate the required capability loadSession")),
            "{refusal:?}"
        );
        assert_eq!(
            serde_json::to_value(&refusal).expect("serialize")["refusal"],
            "probe_failed"
        );

        let advertised = probe(
            AgentSoftware::Acp,
            Backend::AcpAdapter,
            &entry.probe,
            &environment,
            Some(&command(true)),
        )
        .await;
        let ProbeOutcome::Succeeded {
            executable_digest, ..
        } = &advertised
        else {
            panic!("the mock ACP agent advertising loadSession was not probed: {advertised:?}");
        };
        assert_eq!(executable_digest, &sha256_of(&mock_agent));
        // Negotiation is not admission: the ACP entry declares no tested
        // range, so selection still refuses it (fail closed until proof).
        assert!(
            registry()
                .select_software(AgentSoftware::Acp, Backend::AcpAdapter, &advertised)
                .is_err(),
            "{advertised:?}"
        );
    }
}
