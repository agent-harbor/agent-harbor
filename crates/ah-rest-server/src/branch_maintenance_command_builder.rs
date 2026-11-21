// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command-backed Layer-4 artifact builder for local branch maintenance.

use ah_domain_types::starting_point::{
    StartingPointArtifactKind, StartingPointExecutionEnvironmentKind,
};
use ah_process_output::ReliableOutput;
use ah_starting_point::branch_maintenance::{
    BranchMaintenanceError, Layer4ArtifactBuilder, Layer4ArtifactSummary, Layer4BuildRequest,
};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) const STARTING_POINT_DB_URL_ENV: &str = "AH_STARTING_POINT_DB_URL";

/// Builds Layer-4 artifacts by invoking `ah vm starting-point --json`.
///
/// This is intentionally narrow: only local project checkouts and the local
/// recipe-backed devcontainer/local-VM image kinds are supported. Remote repos
/// and cloud artifacts fail before any command is spawned.
#[derive(Clone)]
pub struct CommandBackedLayer4ArtifactBuilder {
    command_path: Result<PathBuf, String>,
    database_url: Result<Option<OsString>, String>,
    runner: Arc<dyn Layer4StartingPointCommandRunner>,
}

impl std::fmt::Debug for CommandBackedLayer4ArtifactBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandBackedLayer4ArtifactBuilder")
            .field("command_path", &self.command_path)
            .field(
                "database_url",
                &database_url_debug_state(&self.database_url),
            )
            .finish_non_exhaustive()
    }
}

fn database_url_debug_state(database_url: &Result<Option<OsString>, String>) -> &'static str {
    match database_url {
        Ok(Some(_)) => "configured",
        Ok(None) => "default",
        Err(_) => "invalid",
    }
}

impl CommandBackedLayer4ArtifactBuilder {
    pub fn from_current_exe() -> Self {
        Self {
            command_path: std::env::current_exe()
                .map_err(|error| format!("std::env::current_exe failed: {error}")),
            database_url: Ok(None),
            runner: default_command_runner(),
        }
    }

    pub fn from_current_exe_for_database(database_path: &str) -> Self {
        Self {
            command_path: std::env::current_exe()
                .map_err(|error| format!("std::env::current_exe failed: {error}")),
            database_url: child_database_url(database_path).map(Some),
            runner: default_command_runner(),
        }
    }

    #[cfg(test)]
    fn with_runner(
        command_path: impl Into<PathBuf>,
        runner: Arc<dyn Layer4StartingPointCommandRunner>,
    ) -> Self {
        Self {
            command_path: Ok(command_path.into()),
            database_url: Ok(None),
            runner,
        }
    }

    #[cfg(test)]
    fn with_runner_and_database_path(
        command_path: impl Into<PathBuf>,
        database_path: &str,
        runner: Arc<dyn Layer4StartingPointCommandRunner>,
    ) -> Self {
        Self {
            command_path: Ok(command_path.into()),
            database_url: child_database_url(database_path).map(Some),
            runner,
        }
    }
}

#[async_trait]
impl Layer4ArtifactBuilder for CommandBackedLayer4ArtifactBuilder {
    async fn build_layer4_artifact(
        &self,
        request: Layer4BuildRequest,
    ) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
        let repo_path = local_repo_path(&request)?;
        let backend = backend_for_request(&request)?;
        let command_path = self.command_path.clone().map_err(|message| {
            build_error(
                &request,
                format!("could not resolve the ah executable for Layer-4 build: {message}"),
            )
        })?;
        let database_url = self.database_url.clone().map_err(|message| {
            build_error(
                &request,
                format!(
                    "could not prepare the starting-point database for Layer-4 build: {message}"
                ),
            )
        })?;
        let invocation = starting_point_invocation(
            command_path,
            repo_path,
            &request.resolved_source_commit,
            backend,
            database_url,
        );
        let output = self
            .runner
            .run(invocation)
            .await
            .map_err(|message| build_error(&request, message))?;
        if !output.success {
            return Err(build_error(
                &request,
                format!(
                    "ah vm starting-point exited with {}; stderr: {}; stdout: {}",
                    output.status,
                    output_excerpt(&output.stderr),
                    output_excerpt(&output.stdout)
                ),
            ));
        }
        parse_starting_point_summary(&request, &output.stdout)
    }
}

fn local_repo_path(request: &Layer4BuildRequest) -> Result<PathBuf, BranchMaintenanceError> {
    // Callers may pass either a raw filesystem path (`/home/x/repo` or
    // `C:\Users\x\repo`) or a `file://` URL (`file:///home/x/repo`,
    // `file:///C:/Users/x/repo`).  The REST session-launch path in
    // particular normalises to `file://` before persisting.  Try URL
    // form first, then fall through to a plain path.  Without the URL
    // branch, Windows sessions whose `repo_url` is `file:///C:/…` are
    // interpreted as a literal `file:/C:/…` path (or worse on POSIX),
    // never resolve, and Layer-4 build-on-miss silently drops those
    // sessions into `status=completed` before the client can even
    // observe them.
    let candidate: PathBuf = if request.key.repo_url.starts_with("file://") {
        match url::Url::parse(&request.key.repo_url) {
            Ok(url) if url.scheme() == "file" => match url.to_file_path() {
                Ok(p) => p,
                Err(_) => PathBuf::from(&request.key.repo_url),
            },
            _ => PathBuf::from(&request.key.repo_url),
        }
    } else {
        PathBuf::from(&request.key.repo_url)
    };
    if candidate.is_dir() {
        return Ok(candidate);
    }
    Err(build_error(
        request,
        format!(
            "repo_url '{}' is not an existing local directory; command-backed Layer-4 branch maintenance only supports local project checkouts",
            request.key.repo_url
        ),
    ))
}

fn backend_for_request(
    request: &Layer4BuildRequest,
) -> Result<&'static str, BranchMaintenanceError> {
    let key = &request.key;
    match (key.environment.kind, key.artifact_kind) {
        (
            StartingPointExecutionEnvironmentKind::Devcontainer,
            StartingPointArtifactKind::OciImage,
        ) => devcontainer_backend(&key.environment.name).ok_or_else(|| {
            build_error(
                request,
                format!(
                    "unsupported devcontainer environment name '{}' for command-backed Layer-4 build; supported local backend names are docker/default-devcontainer",
                    key.environment.name
                ),
            )
        }),
        (
            StartingPointExecutionEnvironmentKind::LocalVm,
            StartingPointArtifactKind::LocalVmImage,
        ) => local_vm_backend(&key.environment.name).ok_or_else(|| {
            build_error(
                request,
                format!(
                    "unsupported local-vm environment name '{}' for command-backed Layer-4 build; supported local backend names include qemu/qemu-linux, lima/lima-default, hyperv/hyperv-default, tart-macos, and tart-linux-arm",
                    key.environment.name
                ),
            )
        }),
        _ => Err(build_error(
            request,
            format!(
                "unsupported Layer-4 build target: environment kind {:?}, environment name '{}', artifact kind {}; this command-backed bridge currently supports devcontainer/oci-image and local-vm/local-vm-image only",
                key.environment.kind,
                key.environment.name,
                key.artifact_kind.as_str()
            ),
        )),
    }
}

fn devcontainer_backend(environment_name: &str) -> Option<&'static str> {
    match environment_name {
        "docker" | "default-devcontainer" | "docker-devcontainer" | "devcontainer" => {
            Some("docker")
        }
        _ => None,
    }
}

fn local_vm_backend(environment_name: &str) -> Option<&'static str> {
    match environment_name {
        "qemu" | "qemu-linux" | "qemu-kvm" | "qemu-default" => Some("qemu"),
        "lima" | "lima-default" | "lima-linux" => Some("lima"),
        "hyperv" | "hyperv-default" | "hyperv-windows" => Some("hyperv"),
        "tart-macos" => Some("tart-macos"),
        "tart-linux-arm" => Some("tart-linux-arm"),
        _ => None,
    }
}

fn starting_point_invocation(
    program: PathBuf,
    cwd: PathBuf,
    resolved_commit: &str,
    backend: &str,
    database_url: Option<OsString>,
) -> Layer4CommandInvocation {
    let env = database_url
        .map(|database_url| vec![(OsString::from(STARTING_POINT_DB_URL_ENV), database_url)])
        .unwrap_or_default();
    Layer4CommandInvocation {
        program,
        cwd,
        env,
        args: vec![
            OsString::from("vm"),
            OsString::from("starting-point"),
            OsString::from("--json"),
            OsString::from("--clean"),
            OsString::from("--ref"),
            OsString::from(resolved_commit),
            OsString::from("--backend"),
            OsString::from(backend),
        ],
    }
}

pub(crate) fn child_database_url(database_path: &str) -> Result<OsString, String> {
    let database_path = database_path.trim();
    if database_path.is_empty() {
        return Err("database_path is empty".to_string());
    }
    if database_path == ":memory:" || database_path == "sqlite::memory:" {
        return Err(
            "in-memory databases cannot be shared with the ah vm starting-point child process"
                .to_string(),
        );
    }
    if database_path.starts_with("postgres:")
        || database_path.starts_with("postgresql:")
        || database_path.starts_with("postgres://")
        || database_path.starts_with("postgresql://")
    {
        return Ok(OsString::from(database_path));
    }
    let sqlite_path = database_path.strip_prefix("sqlite:").unwrap_or(database_path);
    if sqlite_path == ":memory:" {
        return Err(
            "in-memory databases cannot be shared with the ah vm starting-point child process"
                .to_string(),
        );
    }
    let path = PathBuf::from(sqlite_path);
    let absolute = absolute_path(&path).map_err(|error| {
        format!(
            "could not resolve sqlite database path {}: {error}",
            path.display()
        )
    })?;
    Ok(OsString::from(format!("sqlite:{}", absolute.display())))
}

fn absolute_path(path: &Path) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

fn parse_starting_point_summary(
    request: &Layer4BuildRequest,
    stdout: &[u8],
) -> Result<Layer4ArtifactSummary, BranchMaintenanceError> {
    let stdout = std::str::from_utf8(stdout).map_err(|error| {
        build_error(
            request,
            format!("ah vm starting-point stdout was not UTF-8 JSON: {error}"),
        )
    })?;
    let value: Value = serde_json::from_str(stdout.trim()).map_err(|error| {
        build_error(
            request,
            format!("ah vm starting-point returned malformed JSON: {error}"),
        )
    })?;

    non_empty_string(value.pointer("/build/image")).ok_or_else(|| {
        build_error(
            request,
            "ah vm starting-point JSON did not include usable build.image metadata",
        )
    })?;
    let artifact = value.get("artifact").and_then(Value::as_object).ok_or_else(|| {
        build_error(
            request,
            "ah vm starting-point JSON did not include an artifact object",
        )
    })?;
    let artifact_identity = artifact
        .get("artifact_identity")
        .and_then(non_empty_value_string)
        .ok_or_else(|| {
            build_error(
                request,
                "ah vm starting-point artifact JSON did not include artifact.artifact_identity",
            )
        })?
        .to_string();
    let resolved_source_commit = artifact
        .get("resolved_source_commit")
        .and_then(non_empty_value_string)
        .or_else(|| value.get("resolved_ref").and_then(non_empty_value_string))
        .ok_or_else(|| {
            build_error(
                request,
                "ah vm starting-point artifact JSON did not include artifact.resolved_source_commit",
            )
        })?
        .to_string();
    if resolved_source_commit != request.resolved_source_commit {
        return Err(build_error(
            request,
            format!(
                "ah vm starting-point resolved commit mismatch: requested {}, JSON reported {}",
                request.resolved_source_commit, resolved_source_commit
            ),
        ));
    }

    Ok(Layer4ArtifactSummary {
        artifact_identity,
        resolved_source_commit,
        source_ref: artifact.get("source_ref").and_then(non_empty_value_string).map(str::to_string),
        created_at: Utc::now(),
    })
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value.and_then(non_empty_value_string)
}

fn non_empty_value_string(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|value| !value.is_empty())
}

fn build_error(request: &Layer4BuildRequest, message: impl Into<String>) -> BranchMaintenanceError {
    BranchMaintenanceError::Build {
        repo_url: request.key.repo_url.clone(),
        ref_name: request.key.ref_name.clone(),
        commit: request.resolved_source_commit.clone(),
        message: message.into(),
    }
}

fn output_excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "<empty>".to_string();
    }
    const MAX_CHARS: usize = 2048;
    let mut excerpt = trimmed.chars().take(MAX_CHARS).collect::<String>();
    if trimmed.chars().count() > MAX_CHARS {
        excerpt.push_str("...");
    }
    excerpt
}

fn default_command_runner() -> Arc<dyn Layer4StartingPointCommandRunner> {
    #[cfg(test)]
    if let Some(runner) = test_command_runner() {
        return runner;
    }
    Arc::new(StdLayer4StartingPointCommandRunner)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layer4CommandInvocation {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) env: Vec<(OsString, OsString)>,
    pub(crate) cwd: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layer4CommandOutput {
    pub(crate) success: bool,
    pub(crate) status: String,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

#[async_trait]
pub(crate) trait Layer4StartingPointCommandRunner: Send + Sync {
    async fn run(&self, invocation: Layer4CommandInvocation)
    -> Result<Layer4CommandOutput, String>;
}

/// `ah vm starting-point`, which runs a repository's provisioning: it inherits
/// none of the server's secrets ([`ah_core::server_secrets`]), and is given
/// explicitly what it needs ([`Layer4CommandInvocation::env`]).
fn layer4_command(invocation: &Layer4CommandInvocation) -> std::process::Command {
    let mut command = std::process::Command::new(&invocation.program);
    ah_core::server_secrets::scrub_std(&mut command);
    command
        .args(&invocation.args)
        .envs(invocation.env.iter().map(|(key, value)| (key, value)))
        .current_dir(&invocation.cwd);
    command
}

/// Hand the child the daemon key of the database its
/// [`STARTING_POINT_DB_URL_ENV`] names, when this process holds one
/// (`ah_local_db::daemon_db_key`). A handoff that cannot be prepared fails
/// the run: the child would meet an encrypted file without a key.
#[cfg(unix)]
fn hand_database_key(
    command: &mut std::process::Command,
    invocation: &Layer4CommandInvocation,
) -> Result<Option<ah_core::daemon_db_key_handoff::ChildKeyHandoff>, String> {
    let Some(database) = invocation
        .env
        .iter()
        .find(|(key, _)| key == STARTING_POINT_DB_URL_ENV)
        .and_then(|(_, url)| url.to_str())
        .and_then(ah_local_db::sqlite_file_of_url)
    else {
        return Ok(None);
    };
    ah_core::daemon_db_key_handoff::hand_daemon_database_key_to_child(command, &database)
        .map_err(|error| format!("cannot hand the database key to ah vm starting-point: {error}"))
}

#[derive(Debug, Default)]
struct StdLayer4StartingPointCommandRunner;

#[async_trait]
impl Layer4StartingPointCommandRunner for StdLayer4StartingPointCommandRunner {
    async fn run(
        &self,
        invocation: Layer4CommandInvocation,
    ) -> Result<Layer4CommandOutput, String> {
        tokio::task::spawn_blocking(move || {
            let mut command = layer4_command(&invocation);
            // SDS3 decision 3c: the child opens the daemon's database, so a
            // daemon that keyed it hands it the key on an inherited pipe
            // (nothing when the database is plaintext or not this process's).
            #[cfg(unix)]
            let _key_handoff = hand_database_key(&mut command, &invocation)?;
            command
                .reliable_output()
                .map(|output| Layer4CommandOutput {
                    success: output.status.success(),
                    status: output.status.to_string(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                })
                .map_err(|error| {
                    format!(
                        "failed to spawn ah vm starting-point from {} with cwd {}: {error}",
                        invocation.program.display(),
                        invocation.cwd.display()
                    )
                })
        })
        .await
        .map_err(|error| format!("ah vm starting-point runner task failed: {error}"))?
    }
}

#[cfg(test)]
static TEST_COMMAND_RUNNER: std::sync::OnceLock<
    std::sync::Mutex<Option<Arc<dyn Layer4StartingPointCommandRunner>>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
fn test_command_runner() -> Option<Arc<dyn Layer4StartingPointCommandRunner>> {
    TEST_COMMAND_RUNNER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("test command runner mutex")
        .clone()
}

#[cfg(test)]
pub(crate) struct TestCommandRunnerGuard {
    previous: Option<Arc<dyn Layer4StartingPointCommandRunner>>,
}

#[cfg(test)]
impl Drop for TestCommandRunnerGuard {
    fn drop(&mut self) {
        *TEST_COMMAND_RUNNER
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .expect("test command runner mutex") = self.previous.take();
    }
}

#[cfg(test)]
pub(crate) fn install_test_command_runner(
    runner: Arc<dyn Layer4StartingPointCommandRunner>,
) -> TestCommandRunnerGuard {
    let mut guard = TEST_COMMAND_RUNNER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("test command runner mutex");
    let previous = guard.replace(runner);
    TestCommandRunnerGuard { previous }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::starting_point::{
        StartingPointArchitecture, StartingPointExecutionEnvironment,
    };
    use ah_starting_point::branch_maintenance::{BranchMaintenanceKey, RefreshTrigger};
    use anyhow::{Result, ensure};
    use std::path::Path;
    use std::sync::Mutex;

    /// `ah vm starting-point` inherits no server secret, and is given what its
    /// invocation names. Read from a real process.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_starting_point_build_inherits_no_server_secret() {
        std::env::set_var("AH_JWT_SECRET", "SERVER-SECRET");
        std::env::set_var("AH_PLAIN_MARKER", "kept");
        let output = ah_process_output::ReliableOutput::reliable_output(&mut layer4_command(
            &Layer4CommandInvocation {
                program: "env".into(),
                args: Vec::new(),
                env: vec![("AH_DATABASE_URL".into(), "named-by-the-invocation".into())],
                cwd: std::env::temp_dir(),
            },
        ));
        std::env::remove_var("AH_JWT_SECRET");
        std::env::remove_var("AH_PLAIN_MARKER");
        let seen = String::from_utf8(output.unwrap().stdout).unwrap();
        assert!(
            seen.contains("AH_PLAIN_MARKER=kept"),
            "vacuity guard: {seen}"
        );
        assert!(
            seen.contains("AH_DATABASE_URL=named-by-the-invocation"),
            "{seen}"
        );
        assert!(!seen.contains("SERVER-SECRET"), "{seen}");
    }

    #[derive(Debug)]
    struct RecordingRunner {
        calls: Mutex<Vec<Layer4CommandInvocation>>,
        output: Layer4CommandOutput,
    }

    #[async_trait]
    impl Layer4StartingPointCommandRunner for RecordingRunner {
        async fn run(
            &self,
            invocation: Layer4CommandInvocation,
        ) -> std::result::Result<Layer4CommandOutput, String> {
            self.calls.lock().expect("recording runner calls mutex").push(invocation);
            Ok(self.output.clone())
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_invokes_safe_argv_and_cwd_for_local_vm() -> Result<()> {
        let log_path = test_log_path("command_builder_invokes_safe_argv_and_cwd_for_local_vm")?;
        append_log(&log_path, "starting argv/cwd test\n")?;
        let repo = tempfile::tempdir()?;
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output(commit, "sp-artifact-local-vm"),
        });
        let builder =
            CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner.clone());

        let summary = builder.build_layer4_artifact(request(repo.path(), commit)).await?;
        ensure!(
            summary.artifact_identity == "sp-artifact-local-vm",
            "{}",
            log_context(&log_path, "summary did not use artifact identity from JSON")
        );
        let calls = runner.calls.lock().expect("recording runner calls mutex");
        ensure!(
            calls.len() == 1,
            "{}",
            log_context(
                &log_path,
                &format!("expected one call, got {}", calls.len())
            )
        );
        let call = &calls[0];
        ensure!(
            call.cwd == repo.path(),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "expected cwd {}, got {}",
                    repo.path().display(),
                    call.cwd.display()
                )
            )
        );
        let args = string_args(call)?;
        let expected_args = vec![
            "vm".to_string(),
            "starting-point".to_string(),
            "--json".to_string(),
            "--clean".to_string(),
            "--ref".to_string(),
            commit.to_string(),
            "--backend".to_string(),
            "qemu".to_string(),
        ];
        ensure!(
            args == expected_args,
            "{}",
            log_context(&log_path, &format!("unexpected argv: {args:?}"))
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_accepts_file_url_for_local_checkout() -> Result<()> {
        let log_path = test_log_path("command_builder_accepts_file_url_for_local_checkout")?;
        append_log(&log_path, "starting file URL local checkout test\n")?;
        let repo = tempfile::tempdir()?;
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output(commit, "sp-artifact-file-url"),
        });
        let builder =
            CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner.clone());
        let mut request = request(repo.path(), commit);
        request.key.repo_url = url::Url::from_directory_path(repo.path())
            .map_err(|_| anyhow::anyhow!("failed to build file URL for {}", repo.path().display()))?
            .to_string();

        let summary = builder.build_layer4_artifact(request).await?;
        ensure!(
            summary.artifact_identity == "sp-artifact-file-url",
            "{}",
            log_context(&log_path, "summary did not use artifact identity from JSON")
        );
        let calls = runner.calls.lock().expect("recording runner calls mutex");
        ensure!(
            calls.len() == 1,
            "{}",
            log_context(
                &log_path,
                &format!("expected one call, got {}", calls.len())
            )
        );
        ensure!(
            calls[0].cwd == repo.path(),
            "{}",
            log_context(
                &log_path,
                &format!(
                    "expected cwd {}, got {}",
                    repo.path().display(),
                    calls[0].cwd.display()
                )
            )
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_passes_configured_database_url_to_child() -> Result<()> {
        let log_path = test_log_path("command_builder_passes_configured_database_url_to_child")?;
        append_log(&log_path, "starting database env test\n")?;
        let repo = tempfile::tempdir()?;
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let db_path = repo.path().join("rest.sqlite");
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output(commit, "sp-artifact-db-env"),
        });
        let builder = CommandBackedLayer4ArtifactBuilder::with_runner_and_database_path(
            "/tmp/fake-ah",
            db_path.to_str().expect("utf-8 db path"),
            runner.clone(),
        );

        builder.build_layer4_artifact(request(repo.path(), commit)).await?;
        let calls = runner.calls.lock().expect("recording runner calls mutex");
        let db_env = calls[0]
            .env
            .iter()
            .find(|(key, _)| key.to_string_lossy() == STARTING_POINT_DB_URL_ENV)
            .map(|(_, value)| value.to_string_lossy().to_string());
        ensure!(
            db_env == Some(format!("sqlite:{}", db_path.display())),
            "{}",
            log_context(&log_path, &format!("unexpected db env: {db_env:?}"))
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_unshareable_in_memory_database() -> Result<()> {
        let log_path =
            test_log_path("command_builder_fails_closed_for_unshareable_in_memory_database")?;
        append_log(&log_path, "starting in-memory db failure test\n")?;
        let repo = tempfile::tempdir()?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output("commit", "artifact"),
        });
        let builder = CommandBackedLayer4ArtifactBuilder::with_runner_and_database_path(
            "/tmp/fake-ah",
            ":memory:",
            runner.clone(),
        );

        let error = builder
            .build_layer4_artifact(request(repo.path(), "commit"))
            .await
            .expect_err("in-memory database should fail closed");
        ensure!(
            error.to_string().contains("in-memory databases cannot be shared"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        ensure!(
            runner.calls.lock().expect("recording runner calls mutex").is_empty(),
            "{}",
            log_context(&log_path, "in-memory database unexpectedly invoked command")
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_remote_repo_without_invoking_command() -> Result<()> {
        let log_path =
            test_log_path("command_builder_fails_closed_for_remote_repo_without_invoking_command")?;
        append_log(&log_path, "starting remote repo failure test\n")?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output("commit", "artifact"),
        });
        let builder =
            CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner.clone());
        let mut request = request(Path::new("."), "commit");
        request.key.repo_url = "https://example.test/repo.git".to_string();

        let error = builder
            .build_layer4_artifact(request)
            .await
            .expect_err("remote repo should fail closed");
        ensure!(
            error.to_string().contains("not an existing local directory"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        ensure!(
            runner.calls.lock().expect("recording runner calls mutex").is_empty(),
            "{}",
            log_context(&log_path, "remote repo unexpectedly invoked command")
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_unsupported_environment_artifact_kind() -> Result<()>
    {
        let log_path = test_log_path(
            "command_builder_fails_closed_for_unsupported_environment_artifact_kind",
        )?;
        append_log(&log_path, "starting unsupported target failure test\n")?;
        let repo = tempfile::tempdir()?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: json_output("commit", "artifact"),
        });
        let builder =
            CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner.clone());
        let mut request = request(repo.path(), "commit");
        request.key.environment.kind = StartingPointExecutionEnvironmentKind::CloudVm;
        request.key.artifact_kind = StartingPointArtifactKind::CloudVmImage;

        let error = builder
            .build_layer4_artifact(request)
            .await
            .expect_err("cloud target should fail closed");
        ensure!(
            error.to_string().contains("unsupported Layer-4 build target"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        ensure!(
            runner.calls.lock().expect("recording runner calls mutex").is_empty(),
            "{}",
            log_context(&log_path, "unsupported target unexpectedly invoked command")
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_nonzero_command() -> Result<()> {
        let log_path = test_log_path("command_builder_fails_closed_for_nonzero_command")?;
        append_log(&log_path, "starting nonzero command failure test\n")?;
        let repo = tempfile::tempdir()?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: Layer4CommandOutput {
                success: false,
                status: "exit status: 42".to_string(),
                stdout: b"partial output".to_vec(),
                stderr: b"boom".to_vec(),
            },
        });
        let builder = CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner);

        let error = builder
            .build_layer4_artifact(request(repo.path(), "commit"))
            .await
            .expect_err("nonzero command should fail closed");
        ensure!(
            error.to_string().contains("exited with exit status: 42")
                && error.to_string().contains("boom"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_malformed_json() -> Result<()> {
        let log_path = test_log_path("command_builder_fails_closed_for_malformed_json")?;
        append_log(&log_path, "starting malformed JSON failure test\n")?;
        let repo = tempfile::tempdir()?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: Layer4CommandOutput {
                success: true,
                status: "exit status: 0".to_string(),
                stdout: b"not json".to_vec(),
                stderr: Vec::new(),
            },
        });
        let builder = CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner);

        let error = builder
            .build_layer4_artifact(request(repo.path(), "commit"))
            .await
            .expect_err("malformed JSON should fail closed");
        ensure!(
            error.to_string().contains("malformed JSON"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn command_builder_fails_closed_for_missing_artifact_metadata() -> Result<()> {
        let log_path = test_log_path("command_builder_fails_closed_for_missing_artifact_metadata")?;
        append_log(&log_path, "starting missing metadata failure test\n")?;
        let repo = tempfile::tempdir()?;
        let runner = Arc::new(RecordingRunner {
            calls: Mutex::new(Vec::new()),
            output: Layer4CommandOutput {
                success: true,
                status: "exit status: 0".to_string(),
                stdout: br#"{"build":{"image":"oci://image"},"artifact":{}}"#.to_vec(),
                stderr: Vec::new(),
            },
        });
        let builder = CommandBackedLayer4ArtifactBuilder::with_runner("/tmp/fake-ah", runner);

        let error = builder
            .build_layer4_artifact(request(repo.path(), "commit"))
            .await
            .expect_err("missing artifact metadata should fail closed");
        ensure!(
            error.to_string().contains("artifact.artifact_identity"),
            "{}",
            log_context(&log_path, &format!("unexpected error: {error}"))
        );
        Ok(())
    }

    fn request(repo: &Path, commit: &str) -> Layer4BuildRequest {
        Layer4BuildRequest {
            key: BranchMaintenanceKey {
                project: "agent-harbor".to_string(),
                repo_url: repo.display().to_string(),
                ref_name: "refs/heads/main".to_string(),
                environment: StartingPointExecutionEnvironment {
                    kind: StartingPointExecutionEnvironmentKind::LocalVm,
                    name: "qemu-linux".to_string(),
                },
                architecture: StartingPointArchitecture {
                    os: "linux".to_string(),
                    arch: "x86_64".to_string(),
                    variant: None,
                },
                artifact_kind: StartingPointArtifactKind::LocalVmImage,
            },
            resolved_source_commit: commit.to_string(),
            trigger: RefreshTrigger::Manual,
        }
    }

    fn json_output(commit: &str, artifact_identity: &str) -> Layer4CommandOutput {
        Layer4CommandOutput {
            success: true,
            status: "exit status: 0".to_string(),
            stdout: serde_json::to_vec(&serde_json::json!({
                "build": {
                    "image": "oci://local-starting-point"
                },
                "artifact": {
                    "artifact_identity": artifact_identity,
                    "resolved_source_commit": commit
                }
            }))
            .expect("serialize fake JSON"),
            stderr: Vec::new(),
        }
    }

    fn string_args(invocation: &Layer4CommandInvocation) -> Result<Vec<String>> {
        invocation
            .args
            .iter()
            .map(|arg| arg.clone().into_string().map_err(|_| anyhow::anyhow!("non-UTF-8 arg")))
            .collect()
    }

    fn test_log_path(test_name: &str) -> Result<PathBuf> {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join("branch-maintenance-command-builder");
        std::fs::create_dir_all(&log_dir)?;
        Ok(log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4())))
    }

    fn append_log(log_path: &Path, message: &str) -> Result<()> {
        use std::io::Write;

        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log_path)?;
        file.write_all(message.as_bytes())?;
        Ok(())
    }

    fn log_context(log_path: &Path, message: &str) -> String {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("{message}; log={} size={}B", log_path.display(), size)
    }
}
