// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah webui` subcommand
//!
//! Thin discover-or-spawn-then-print-URL alias. The unified daemon
//! (`ah daemon serve`) hosts the REST/SSE server; this command only
//! ensures the daemon is running, reads its PID file to discover the
//! REST endpoint, and prints the URL.
//!
//! Legacy flags (`--host`, `--port`, `--open`) are preserved. Host/port
//! are passed to the spawned daemon via `AH_REST_HOST` / `AH_REST_PORT`
//! env vars; if a daemon is already running with a different binding the
//! command exits non-zero so the user can stop the existing daemon.

use std::net::IpAddr;

use anyhow::{Context, Result, bail};
use clap::Args;
use tracing::{info, warn};

use ah_logging::get_standard_log_path_for_component;
use ah_server::client::EnsureDaemonOptions;
use ah_server::pidfile::read_pid_file;

use crate::daemon::{resolve_active_pid_file_path, resolve_control_socket_path};

/// Arguments for the `ah webui` subcommand.
#[derive(Args, Debug, Clone)]
#[command(about = "Start the Agent Harbor WebUI server")]
pub struct WebuiArgs {
    /// Host address to bind to.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,

    /// Port to listen on. If not specified, the daemon allocates one
    /// starting at 3001.
    #[arg(long)]
    pub port: Option<u16>,

    /// Open the WebUI in the default browser after starting.
    #[arg(long)]
    pub open: bool,
}

impl WebuiArgs {
    pub async fn run(self) -> Result<()> {
        run_thin(self, &mut std::io::stdout()).await
    }
}

/// Test-friendly entry that writes the URL to a caller-provided sink.
pub async fn run_thin<W: std::io::Write>(args: WebuiArgs, mut out: W) -> Result<()> {
    // SC2 (B): the default PID file is now `server.pid`; if a pre-SC2
    // daemon left its `daemon.pid` behind we still want to discover it
    // for the duration of the migration window.
    let pid_file_path = resolve_active_pid_file_path();
    let control_sock_path = resolve_control_socket_path(None);

    let exe = std::env::current_exe().context("locating current executable")?;
    let log_file = get_standard_log_path_for_component("daemon");
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // SC2 (B): the spawned process is now `ah server start --no-access-point-loop`
    // (the unified server WITHOUT the access-point ACP loop, which is
    // exactly what the legacy `ah daemon serve` payload covered).
    // `ah daemon serve` itself is a deprecation alias for the same
    // path — see Commit C — but we prefer the canonical name in the
    // spawn argv so logs and process listings make it obvious which
    // command is responsible.
    let spawn_args: Vec<std::ffi::OsString> = vec![
        exe.clone().into(),
        "--log-file".into(),
        log_file.into(),
        "server".into(),
        "start".into(),
        "--no-access-point-loop".into(),
    ];

    let mut spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        std::env::vars_os().collect();
    // `--host`/`--port` flow to the daemon via env so the existing argv
    // does not need bespoke flag-pumping. The daemon honors both env
    // vars; ServeArgs::run reads them after parsing clap.
    spawn_env.push(("AH_REST_HOST".into(), args.host.to_string().into()));
    if let Some(port) = args.port {
        spawn_env.push(("AH_REST_PORT".into(), port.to_string().into()));
    }
    let payload_version = crate::daemon::payload_version_for_executable(&exe);
    spawn_env.retain(|(key, _)| key != std::ffi::OsStr::new("AH_DAEMON_PAYLOAD_VERSION"));
    spawn_env.push((
        std::ffi::OsString::from("AH_DAEMON_PAYLOAD_VERSION"),
        std::ffi::OsString::from(&payload_version),
    ));

    let opts = EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path: control_sock_path.clone(),
        spawn_args,
        spawn_env,
        expected_version: Some(payload_version),
        version_match: ah_server::client::PayloadVersionMatch::AllowAny,
        // Generous: a cold daemon start under load runs migrations + binds its
        // sockets and can take tens of seconds while still making progress;
        // giving up early would fail to reach a healthy daemon in the field.
        overall_timeout: ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
    };

    let stream = ah_server::ensure_daemon_running(opts)
        .await
        .context("ensuring unified daemon is running")?;
    drop(stream);

    // Re-resolve after `ensure_daemon_running` returns, since the
    // spawned `ah server start` writes to `server.pid` first; the
    // legacy `daemon.pid` shim is written immediately after, but our
    // initial `resolve_active_pid_file_path` may have picked the
    // legacy path if a stale `daemon.pid` was on disk at startup.
    let pid_file_path = resolve_active_pid_file_path();

    let pid = read_pid_file(&pid_file_path)
        .with_context(|| format!("reading PID file {}", pid_file_path.display()))?;

    let rest = pid.rest.ok_or_else(|| {
        anyhow::anyhow!(
            "daemon at {} did not advertise a REST endpoint; \
             ensure the daemon was started without --no-rest",
            pid_file_path.display()
        )
    })?;

    if let Some(requested) = args.port {
        if requested != rest.port {
            bail!(
                "daemon already running on port {} but --port {} was requested; \
                 stop the existing daemon to change the bound port",
                rest.port,
                requested
            );
        }
    }
    if args.host.to_string() != rest.host {
        warn!(
            requested = %args.host,
            actual = %rest.host,
            "daemon REST is bound to a different host than --host requested"
        );
    }

    let url = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, &rest)?;
    let url = format!("{url}/");
    info!("Agent Harbor WebUI: {}", url);

    writeln!(out, "{}", url).context("writing URL to stdout")?;

    if args.open {
        if let Err(err) = open_browser(&url) {
            warn!("Could not open browser: {}", err);
        }
    }

    Ok(())
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd").args(["/C", "start", url]).spawn()?;
    }
    Ok(())
}
