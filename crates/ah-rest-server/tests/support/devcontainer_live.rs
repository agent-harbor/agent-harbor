// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared live Docker/Podman fixtures for devcontainer OCI launcher tests.

use std::fs;
use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const DOCKERFILE: &str = r#"FROM busybox:1.36.1
RUN mkdir -p /usr/local/bin /workspace /tmp/ah-web-root/api/v1
COPY ah /usr/local/bin/ah
COPY wget /usr/local/bin/wget
COPY nohup /usr/local/bin/nohup
RUN chmod +x /usr/local/bin/ah /usr/local/bin/wget /usr/local/bin/nohup
ENV PATH="/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
WORKDIR /workspace
"#;

// This support module is compiled independently into each integration test
// binary. The contract target image helpers are used by the task-launch live
// test, but not by the launcher-only live test that also imports this module.
#[allow(dead_code)]
const CONTRACT_REST_DOCKERFILE: &str = r#"FROM python:3.12-alpine
RUN mkdir -p /usr/local/bin /usr/local/lib/agent-harbor /workspace /tmp/ah-contract-target
COPY ah /usr/local/bin/ah
COPY wget /usr/local/bin/wget
COPY nohup /usr/local/bin/nohup
COPY contract_rest_target.py /usr/local/lib/agent-harbor/contract_rest_target.py
RUN chmod +x /usr/local/bin/ah /usr/local/bin/wget /usr/local/bin/nohup /usr/local/lib/agent-harbor/contract_rest_target.py
ENV PATH="/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
WORKDIR /workspace
"#;

const AH_SHIM: &str = r#"#!/bin/sh
set -eu

if [ "$#" -ge 1 ] && [ "$1" = "webui" ]; then
    shift
    host="0.0.0.0"
    port="9080"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --host)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --host value" >&2
                    exit 64
                fi
                host="$1"
                ;;
            --host=*)
                host="${1#--host=}"
                ;;
            --port)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --port value" >&2
                    exit 64
                fi
                port="$1"
                ;;
            --port=*)
                port="${1#--port=}"
                ;;
        esac
        shift || true
    done

    mkdir -p /tmp/ah-web-root/api/v1 /workspace
    printf '{"status":"ok"}\n' > /tmp/ah-web-root/api/v1/healthz
    exec busybox httpd -f -p "${host}:${port}" -h /tmp/ah-web-root
fi

if [ "$#" -ge 1 ] && [ "$1" = "health" ]; then
    shift
    if [ "$#" -eq 2 ] && [ "$1" = "--self-test" ] && [ "$2" = "--json" ]; then
        printf '{"passed":true,"message":"shim health ok"}\n'
        exit 0
    fi
fi

printf 'unsupported ah shim invocation:' >&2
for arg in "$@"; do
    printf ' [%s]' "$arg" >&2
done
printf '\n' >&2
exit 64
"#;

#[allow(dead_code)]
const AH_CONTRACT_REST_SHIM: &str = r#"#!/bin/sh
set -eu

if [ "$#" -ge 1 ] && [ "$1" = "webui" ]; then
    shift
    host="0.0.0.0"
    port="9080"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --host)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --host value" >&2
                    exit 64
                fi
                host="$1"
                ;;
            --host=*)
                host="${1#--host=}"
                ;;
            --port)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --port value" >&2
                    exit 64
                fi
                port="$1"
                ;;
            --port=*)
                port="${1#--port=}"
                ;;
        esac
        shift || true
    done

    exec python3 /usr/local/lib/agent-harbor/contract_rest_target.py \
        --host "$host" \
        --port "$port"
fi

if [ "$#" -ge 1 ] && [ "$1" = "health" ]; then
    shift
    if [ "$#" -eq 2 ] && [ "$1" = "--self-test" ] && [ "$2" = "--json" ]; then
        printf '{"passed":true,"message":"contract target health ok"}\n'
        exit 0
    fi
fi

printf 'unsupported ah contract target invocation:' >&2
for arg in "$@"; do
    printf ' [%s]' "$arg" >&2
done
printf '\n' >&2
exit 64
"#;

#[allow(dead_code)]
const CONTRACT_REST_TARGET: &str = r#"#!/usr/bin/env python3
import argparse
import json
import os
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


STATE_DIR = Path("/tmp/ah-contract-target")
STATE_DIR.mkdir(parents=True, exist_ok=True)

COMPLETE_AFTER_SECONDS = float(
    os.environ.get("AH_CONTRACT_TARGET_COMPLETE_AFTER_SECONDS", "-1.0")
)
TERMINAL_MARKER = STATE_DIR / "complete"

state_lock = threading.Lock()
state = {
    "created_at": None,
    "last_request": None,
    "session_id": None,
    "status_reads": 0,
    "task_id": None,
}


def write_text(path, text):
    tmp_path = path.with_suffix(path.suffix + ".tmp")
    tmp_path.write_text(text, encoding="utf-8")
    tmp_path.replace(path)


def write_json(path, value):
    write_text(path, json.dumps(value, indent=2, sort_keys=True) + "\n")


def default_agent():
    return {
        "agent": {"software": "Claude", "version": "latest"},
        "model": "sonnet",
        "count": 1,
        "settings": {},
    }


def current_status(created_at):
    if created_at is None:
        return "queued"
    if TERMINAL_MARKER.exists():
        return "completed"
    if COMPLETE_AFTER_SECONDS >= 0 and time.monotonic() - created_at >= COMPLETE_AFTER_SECONDS:
        return "completed"
    return "running"


def session_payload(session_id, status, request):
    request = request or {}
    repo = request.get("repo") or {}
    agents = request.get("agents") or [default_agent()]
    workspace_path = request.get("workspace_path") or "/workspace"
    working_copy_mode = request.get("working_copy_mode") or "in_place"

    payload = {
        "id": session_id,
        "project_id": request.get("project_id"),
        "task": {
            "prompt": request.get("prompt") or "contract target task",
            "attachments": {},
            "labels": request.get("labels") or {},
        },
        "agent": agents[0],
        "runtime": request.get("runtime") or {"type": "devcontainer"},
        "workspace": {
            "snapshotProvider": working_copy_mode,
            "mountPath": workspace_path,
        },
        "vcs": {
            "repo_url": repo.get("url"),
            "branch": repo.get("branch"),
            "commit": repo.get("commit"),
        },
        "status": status,
        "parentSessionIds": [],
        "links": {
            "self": f"/api/v1/sessions/{session_id}",
            "events": f"/api/v1/sessions/{session_id}/events",
            "logs": f"/api/v1/sessions/{session_id}/logs",
        },
    }
    if request.get("tenant_id") is not None:
        payload["tenant_id"] = request.get("tenant_id")
    return payload


def problem(status, title, detail):
    return {
        "type": "about:blank",
        "title": title,
        "status": status,
        "detail": detail,
        "errors": {},
    }


class Handler(BaseHTTPRequestHandler):
    server_version = "ah-contract-target/1"

    def log_message(self, fmt, *args):
        with (STATE_DIR / "requests.log").open("a", encoding="utf-8") as log:
            log.write("%s - %s\n" % (self.address_string(), fmt % args))

    def send_json(self, status, value):
        body = json.dumps(value, sort_keys=True).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/api/v1/healthz":
            self.send_json(200, {"status": "ok"})
            return

        prefix = "/api/v1/sessions/"
        if not self.path.startswith(prefix):
            self.send_json(404, problem(404, "Not Found", self.path))
            return

        requested_session_id = self.path[len(prefix):].split("/", 1)[0]
        with state_lock:
            session_id = state["session_id"]
            if requested_session_id != session_id:
                self.send_json(
                    404,
                    problem(404, "Session Not Found", requested_session_id),
                )
                return

            state["status_reads"] += 1
            status_reads = state["status_reads"]
            status = current_status(state["created_at"])
            request = state["last_request"]
            write_text(STATE_DIR / "status-read-count", f"{status_reads}\n")
            with (STATE_DIR / "status-history.log").open("a", encoding="utf-8") as log:
                log.write(f"{status_reads} {requested_session_id} {status}\n")

        self.send_json(200, session_payload(requested_session_id, status, request))

    def do_POST(self):
        if self.path != "/api/v1/tasks":
            self.send_json(404, problem(404, "Not Found", self.path))
            return

        length = int(self.headers.get("Content-Length") or "0")
        body = self.rfile.read(length).decode("utf-8") if length else "{}"
        try:
            request = json.loads(body)
        except json.JSONDecodeError as exc:
            self.send_json(400, problem(400, "Invalid JSON", str(exc)))
            return

        task_id = f"contract-task-{uuid.uuid4().hex}"
        session_id = f"contract-session-{uuid.uuid4().hex}"
        response = {
            "task_id": task_id,
            "session_ids": [session_id],
            "status": "running",
            "links": {
                "self": f"/api/v1/tasks/{task_id}",
                "events": f"/api/v1/tasks/{task_id}/events",
                "logs": f"/api/v1/tasks/{task_id}/logs",
            },
        }

        with state_lock:
            state["created_at"] = time.monotonic()
            state["last_request"] = request
            state["session_id"] = session_id
            state["status_reads"] = 0
            state["task_id"] = task_id
            write_text(STATE_DIR / "status-read-count", "0\n")
            write_json(STATE_DIR / "last-create-task.json", request)
            write_json(STATE_DIR / "last-create-task-response.json", response)

        self.send_json(200, response)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=9080)
    args = parser.parse_args()

    write_text(STATE_DIR / "status-read-count", "0\n")
    server = ThreadingHTTPServer((args.host, args.port), Handler)
    server.serve_forever()


if __name__ == "__main__":
    main()
"#;

const WGET_SHIM: &str = r#"#!/bin/sh
set -eu

output="/dev/null"
url=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -q|--quiet)
            ;;
        -O)
            shift
            if [ "$#" -eq 0 ]; then
                exit 2
            fi
            output="$1"
            ;;
        -O*)
            output="${1#-O}"
            ;;
        --timeout=*|-T|--connect-timeout)
            if [ "$1" = "-T" ] || [ "$1" = "--connect-timeout" ]; then
                shift || true
            fi
            ;;
        --*)
            ;;
        -*)
            ;;
        *)
            url="$1"
            ;;
    esac
    shift || true
done

if [ -z "$url" ]; then
    exit 2
fi

exec busybox wget -q -O "$output" "$url"
"#;

const NOHUP_SHIM: &str = r#"#!/bin/sh
trap '' HUP
exec "$@"
"#;

pub struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    pub fn new(suite: &str, test_name: &str) -> Self {
        let log_dir = PathBuf::from("target").join("test-logs").join("ah-rest-server").join(suite);
        fs::create_dir_all(&log_dir).expect("create test log directory");
        let path = log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create test log file");
        Self { path, file }
    }

    pub fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log line");
    }

    pub fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }
}

pub struct ImageCleanupGuard {
    runtime: String,
    image_tag: String,
}

impl ImageCleanupGuard {
    fn new(runtime: &str, image_tag: impl Into<String>) -> Self {
        Self {
            runtime: runtime.to_string(),
            image_tag: image_tag.into(),
        }
    }
}

impl Drop for ImageCleanupGuard {
    fn drop(&mut self) {
        let _ = Command::new(&self.runtime)
            .args(["image", "rm", "-f", &self.image_tag])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub struct ContainerCleanupGuard {
    runtime: String,
    container_name: Option<String>,
}

impl ContainerCleanupGuard {
    pub fn new(runtime: &str, container_name: impl Into<String>) -> Self {
        Self {
            runtime: runtime.to_string(),
            container_name: Some(container_name.into()),
        }
    }

    pub fn disarm(&mut self) {
        self.container_name = None;
    }
}

impl Drop for ContainerCleanupGuard {
    fn drop(&mut self) {
        let Some(container_name) = &self.container_name else {
            return;
        };
        let _ = Command::new(&self.runtime)
            .args(["rm", "-f", container_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn detect_runtime_binary() -> Result<&'static str> {
    if runtime_available("docker") {
        return Ok("docker");
    }
    if runtime_available("podman") {
        return Ok("podman");
    }
    bail!("neither `docker info` nor `podman info` succeeded")
}

pub fn reserve_loopback_port() -> Result<u16> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).context("reserve loopback access-point port")?;
    Ok(listener.local_addr()?.port())
}

pub fn build_live_shim_image(
    runtime: &str,
    image_tag: &str,
    log: &mut TestLog,
) -> Result<ImageCleanupGuard> {
    let build_context = tempfile::tempdir().context("create image build context")?;
    write_image_context(build_context.path()).context("write live smoke image context")?;
    build_image(runtime, image_tag, build_context.path(), log)?;
    Ok(ImageCleanupGuard::new(runtime, image_tag))
}

#[allow(dead_code)]
pub fn build_live_contract_rest_image(
    runtime: &str,
    image_tag: &str,
    log: &mut TestLog,
) -> Result<ImageCleanupGuard> {
    let build_context = tempfile::tempdir().context("create contract REST image build context")?;
    write_contract_rest_image_context(build_context.path())
        .context("write live contract REST image context")?;
    build_image(runtime, image_tag, build_context.path(), log)?;
    Ok(ImageCleanupGuard::new(runtime, image_tag))
}

pub fn container_exists(runtime: &str, container_name: &str) -> Result<bool> {
    let status = Command::new(runtime)
        .args(["container", "inspect", container_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("failed to inspect container `{container_name}`"))?;
    Ok(status.success())
}

pub async fn wait_for_container_absent(runtime: &str, container_name: &str) -> Result<bool> {
    for _ in 0..60 {
        if !container_exists(runtime, container_name)? {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(false)
}

pub async fn assert_host_health_reachable(target_rest_url: &str, log: &mut TestLog) -> Result<()> {
    let health_url = format!("{target_rest_url}/api/v1/healthz");
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .context("build reqwest client")?
        .get(&health_url)
        .send()
        .await
        .with_context(|| format!("GET {health_url} failed; {}", log.context()))?;
    log.record(format!("host_health_status={}", response.status()));
    if !response.status().is_success() {
        bail!(
            "host health endpoint should be reachable at {health_url}. {}",
            log.context()
        );
    }
    Ok(())
}

fn runtime_available(binary: &str) -> bool {
    Command::new(binary)
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn write_image_context(context: &Path) -> Result<()> {
    fs::write(context.join("Dockerfile"), DOCKERFILE)?;
    fs::write(context.join("ah"), AH_SHIM)?;
    fs::write(context.join("wget"), WGET_SHIM)?;
    fs::write(context.join("nohup"), NOHUP_SHIM)?;
    Ok(())
}

#[allow(dead_code)]
fn write_contract_rest_image_context(context: &Path) -> Result<()> {
    fs::write(context.join("Dockerfile"), CONTRACT_REST_DOCKERFILE)?;
    fs::write(context.join("ah"), AH_CONTRACT_REST_SHIM)?;
    fs::write(context.join("wget"), WGET_SHIM)?;
    fs::write(context.join("nohup"), NOHUP_SHIM)?;
    fs::write(
        context.join("contract_rest_target.py"),
        CONTRACT_REST_TARGET,
    )?;
    Ok(())
}

fn build_image(runtime: &str, image_tag: &str, context: &Path, log: &mut TestLog) -> Result<()> {
    let output = Command::new(runtime)
        .args(["build", "-t", image_tag])
        .arg(context)
        .output()
        .with_context(|| format!("failed to execute `{runtime} build`"))?;
    log.record(format!("build_status={}", output.status));
    log.record(format!(
        "build_stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format!(
        "build_stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        bail!(
            "`{runtime} build -t {image_tag} {}` failed; {}",
            context.display(),
            log.context()
        );
    }
    Ok(())
}

fn log_size(path: &Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}
