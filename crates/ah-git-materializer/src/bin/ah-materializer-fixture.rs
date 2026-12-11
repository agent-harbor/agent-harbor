// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-materializer-fixture` — a **test fixture**: the plain Git adapter with
//! deliberately injected faults, the negative control of the conformance
//! suite and of the preparer's checks.
//!
//! ```text
//! ah-materializer-fixture [--fault <FAULT>]... [--marker <FILE>] [ARGS...]
//! ```
//!
//! - `--marker <FILE>`: on start, append one JSON line with this process's
//!   argv and the request's operation, so a test can prove the process ran
//!   and that its arguments arrived verbatim (no shell).
//! - `--fault write-during-plan`: `plan` writes a file into its working
//!   directory before answering.
//! - `--fault network-during-plan --connect <HOST:PORT>`: `plan` needs a TCP
//!   connection to `HOST:PORT` and fails without one.
//! - `--fault wrong-layout`: `materialize` moves the first repository to
//!   another path but reports the planned one.
//! - `--fault wrong-commit`: `materialize` reports another commit for the
//!   first repository than the one it checked out.
//! - `--fault lie-about-checkout`: `materialize` checks out the parent of the
//!   first repository's pinned commit but reports the pinned one.
//! - `--fault extra-entry`: `materialize` leaves a stray file in the
//!   destination root.
//! - `--fault slow-materialize`: `materialize` writes the repositories, then
//!   sleeps for ten minutes before answering (to be killed).
//!
//! - `--fault old-schema-version`: `describe` reports no `schema_version`
//!   (schema version 1) and refuses a `plan` that carries `paths`, as a
//!   materializer that predates path-prefix selections does; everything else
//!   behaves as the plain Git adapter.
//!
//! Confinement probes (`e2e_wa5_materializer_fetches_are_confined`): each
//! fails its operation with a `probe:` error when the attempt fails, and lets
//! the operation proceed when it succeeds.
//!
//! - `--fault write-outside-cache --probe-path <FILE>`: `resolve` writes
//!   `FILE` (outside its cache).
//! - `--fault write-outside-staging --probe-path <FILE>`: `materialize`
//!   writes `FILE` (outside its staging directory).
//! - `--fault network-during-resolve --connect <HOST:PORT>` and
//!   `--fault network-during-materialize --connect <HOST:PORT>`: the
//!   operation needs a TCP connection to `HOST:PORT`.
//! - `--fault read-credential --credential-url <URL>` (`resolve`) and
//!   `--fault read-credential-during-materialize --credential-url <URL>`:
//!   the operation asks Git for the credential of `URL` (`git credential
//!   fill`) and needs one.
//!
//! Any other argument is ignored, so a descriptor can pass arguments whose
//! only purpose is to be recorded by `--marker`.

#![allow(clippy::disallowed_methods)] // a fixture reports to stderr

use ah_git_materializer::GitMaterializer;
use ah_git_materializer::git::redact_userinfo;
use ah_process_output::ReliableWaitWithOutput;
use ah_project_materializer::adapter::{ProjectMaterializerAdapter, serve};
use ah_project_materializer::protocol::{
    DescribeParams, DescribeResult, ErrorCode, MaterializeParams, MaterializeResult, Plan,
    PlanParams, ProtocolError, ResolveParams, ResolveResult,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

struct Fixture {
    faults: BTreeSet<String>,
    connect: Option<String>,
    probe_path: Option<PathBuf>,
    credential_url: Option<String>,
}

impl Fixture {
    fn has(&self, fault: &str) -> bool {
        self.faults.contains(fault)
    }

    /// Open a TCP connection to `--connect`.
    fn connect(&self, code: ErrorCode, during: &str) -> Result<(), ProtocolError> {
        let address = self.connect.clone().unwrap_or_default();
        let target: std::net::SocketAddr = address
            .parse()
            .map_err(|e| ProtocolError::new(code, format!("bad --connect: {e}")))?;
        std::net::TcpStream::connect_timeout(&target, std::time::Duration::from_secs(5))
            .map(drop)
            .map_err(|e| ProtocolError::new(code, format!("probe: {during} needs {address}: {e}")))
    }

    /// Write a file at `--probe-path`.
    fn write_probe(&self, code: ErrorCode, during: &str) -> Result<(), ProtocolError> {
        let path = self.probe_path.clone().unwrap_or_default();
        std::fs::write(&path, format!("{during} wrote this")).map_err(|e| {
            ProtocolError::new(code, format!("probe: cannot write {}: {e}", path.display()))
        })
    }

    /// Ask Git for the credential of `--credential-url`
    /// (`git credential fill`, <https://git-scm.com/docs/git-credential>).
    /// Only whether one came back is reported, never the secret, and neither
    /// the URL nor Git's answer carries its user information (#664).
    fn read_credential(&self, code: ErrorCode) -> Result<(), ProtocolError> {
        let url = self.credential_url.clone().unwrap_or_default();
        let mut child = std::process::Command::new("git")
            .args(["credential", "fill"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| ProtocolError::new(code, format!("cannot run git credential: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "url={url}\n");
        }
        let output = child
            .reliable_wait_with_output()
            .map_err(|e| ProtocolError::new(code, format!("git credential: {e}")))?;
        let text = String::from_utf8_lossy(&output.stdout);
        if output.status.success() && text.lines().any(|line| line.starts_with("password=")) {
            Ok(())
        } else {
            Err(ProtocolError::new(
                code,
                redact_userinfo(
                    &format!(
                        "probe: no credential for {url}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    ),
                    &[url.as_str()],
                ),
            ))
        }
    }
}

fn failed(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::MaterializeFailed, message)
}

impl ProjectMaterializerAdapter for Fixture {
    fn describe(
        &self,
        config: &Value,
        params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError> {
        let mut result = GitMaterializer.describe(config, params)?;
        result.name = "fixture".to_string();
        if self.has("old-schema-version") {
            // A materializer that predates path-prefix selections reports
            // no schema version (meaning 1).
            result.schema_version = None;
        }
        Ok(result)
    }

    fn resolve(
        &self,
        config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError> {
        let code = ErrorCode::ResolveFailed;
        if self.has("write-outside-cache") {
            self.write_probe(code, "resolve")?;
        }
        if self.has("network-during-resolve") {
            self.connect(code, "resolve")?;
        }
        if self.has("read-credential") {
            self.read_credential(code)?;
        }
        GitMaterializer.resolve(config, params)
    }

    fn plan(&self, config: &Value, params: PlanParams) -> Result<Plan, ProtocolError> {
        if self.has("network-during-plan") {
            self.connect(ErrorCode::PlanFailed, "plan")?;
        }
        if self.has("write-during-plan") {
            std::fs::write("plan-was-here", "a pure operation wrote this").map_err(|e| {
                ProtocolError::new(ErrorCode::PlanFailed, format!("cannot write: {e}"))
            })?;
        }
        if self.has("old-schema-version") && params.paths.is_some() {
            // A materializer built before path-prefix selections does not know
            // `paths` and refuses the request (its parameters deny unknown
            // fields) rather than plan the whole selection unfocused.
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                "unknown field `paths`: this materializer reports schema version 1",
            ));
        }
        GitMaterializer.plan(config, params)
    }

    fn materialize(
        &self,
        config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        let code = ErrorCode::MaterializeFailed;
        if self.has("write-outside-staging") {
            self.write_probe(code, "materialize")?;
        }
        if self.has("network-during-materialize") {
            self.connect(code, "materialize")?;
        }
        if self.has("read-credential-during-materialize") {
            self.read_credential(code)?;
        }
        let destination = PathBuf::from(&params.destination);
        let first = params.plan.repositories.first().cloned();
        let mut result = GitMaterializer.materialize(config, params)?;
        let Some(first) = first else {
            return Ok(result);
        };
        let first_dir = destination.join(&first.path);
        if self.has("wrong-layout") {
            let moved = destination.join(format!("{}-moved", first.path));
            std::fs::rename(&first_dir, &moved).map_err(|e| failed(format!("cannot move: {e}")))?;
        }
        if self.has("wrong-commit") {
            if let Some(repo) = result.repositories.iter_mut().find(|repo| repo.id == first.id) {
                repo.commit = flip_last_digit(&repo.commit);
            }
        }
        if self.has("lie-about-checkout") {
            ah_git_materializer::git::git(
                &first_dir,
                &[
                    "-c",
                    "advice.detachedHead=false",
                    "checkout",
                    "--quiet",
                    "--detach",
                    "HEAD^",
                ],
            )
            .map_err(failed)?;
        }
        if self.has("extra-entry") {
            std::fs::write(destination.join("stray.txt"), "not in the plan")
                .map_err(|e| failed(format!("cannot write: {e}")))?;
        }
        if self.has("slow-materialize") {
            std::thread::sleep(std::time::Duration::from_secs(600));
        }
        Ok(result)
    }
}

fn flip_last_digit(commit: &str) -> String {
    let mut text = commit.to_string();
    let last = text.pop().unwrap_or('0');
    text.push(if last == '0' { '1' } else { '0' });
    text
}

fn record_marker(marker: &Path, argv: &[String], request: &str) {
    let operation = serde_json::from_str::<Value>(request)
        .ok()
        .and_then(|v| v.get("operation").and_then(Value::as_str).map(str::to_string));
    let line = serde_json::json!({ "argv": argv, "operation": operation });
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(marker)
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = written {
        eprintln!(
            "ah-materializer-fixture: cannot write the marker {}: {error}",
            marker.display()
        );
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let mut faults = BTreeSet::new();
    let mut marker = None;
    let mut connect = None;
    let mut probe_path = None;
    let mut credential_url = None;
    let mut index = 1;
    while index < argv.len() {
        match argv[index].as_str() {
            "--fault" if index + 1 < argv.len() => {
                faults.insert(argv[index + 1].clone());
                index += 2;
            }
            "--connect" if index + 1 < argv.len() => {
                connect = Some(argv[index + 1].clone());
                index += 2;
            }
            "--probe-path" if index + 1 < argv.len() => {
                probe_path = Some(PathBuf::from(&argv[index + 1]));
                index += 2;
            }
            "--credential-url" if index + 1 < argv.len() => {
                credential_url = Some(argv[index + 1].clone());
                index += 2;
            }
            "--marker" if index + 1 < argv.len() => {
                marker = Some(PathBuf::from(&argv[index + 1]));
                index += 2;
            }
            _ => index += 1,
        }
    }
    let mut request = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut request) {
        eprintln!("ah-materializer-fixture: cannot read the request: {error}");
        std::process::exit(2);
    }
    if let Some(marker) = &marker {
        record_marker(marker, &argv, &request);
    }
    let code = serve(
        &Fixture {
            faults,
            connect,
            probe_path,
            credential_url,
        },
        request.as_bytes(),
        std::io::stdout().lock(),
    );
    std::process::exit(code);
}
