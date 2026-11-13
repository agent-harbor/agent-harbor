// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network enforcement test orchestrator.
//!
//! Runs the probes **inside** `sbx-helper` sandboxes (the previous version ran
//! them on the host, so it never tested the sandbox) and pairs each isolation
//! verdict with a host control that proves the probe can observe a breach:
//!
//! 1. host loopback is unreachable: the host listens on `127.0.0.1:P`; a
//!    sandbox cannot connect (control: the host can);
//! 2. same-port illusion: the host holds TCP+UDP on `Q`; two concurrent
//!    sandboxes each bind `Q` and round-trip a token through their own
//!    listeners (control: binding `Q` on the host fails while it is held);
//! 3. no egress route: connecting to a public address fails with
//!    `ENETUNREACH` inside the sandbox (only loopback exists).
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §4, §7, §14.

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tracing::{error, info};

fn sibling(name: &str) -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe.parent().map(|d| d.join(name)).unwrap_or_else(|| PathBuf::from(name));
    anyhow::ensure!(
        path.is_file(),
        "required helper binary missing: {}",
        path.display()
    );
    Ok(path)
}

fn in_sandbox(helper: &Path, program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(helper);
    cmd.arg("--")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    cmd
}

fn free_port() -> anyhow::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

fn host_loopback_unreachable(helper: &Path, connect: &Path) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?.to_string();
    let control = Command::new(connect).arg(&addr).status()?;
    anyhow::ensure!(
        control.success(),
        "control: host cannot reach its own listener ({control})"
    );
    let sandboxed = in_sandbox(helper, connect, &[&addr]).status()?;
    anyhow::ensure!(
        !sandboxed.success(),
        "sandbox reached the host loopback listener {addr}"
    );
    Ok(())
}

fn same_port_illusion(helper: &Path, tester: &Path) -> anyhow::Result<()> {
    let port = free_port()?;
    let p = port.to_string();
    let host_tcp = TcpListener::bind(("127.0.0.1", port))?;
    let host_udp = UdpSocket::bind(("127.0.0.1", port))?;
    let control = Command::new(tester).args([p.as_str(), "0"]).stdout(Stdio::null()).status()?;
    anyhow::ensure!(
        !control.success(),
        "control: a second bind on the host did not collide"
    );
    let children = [
        in_sandbox(helper, tester, &[&p, "3"]).spawn()?,
        in_sandbox(helper, tester, &[&p, "3"]).spawn()?,
    ];
    for child in children {
        let out = child.reliable_wait_with_output()?;
        anyhow::ensure!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("bound"),
            "a sandbox could not bind/round-trip port {port}: {}",
            out.status
        );
    }
    drop((host_tcp, host_udp));
    Ok(())
}

fn no_egress_route(helper: &Path, connect: &Path) -> anyhow::Result<()> {
    // sbx-helper maps any non-zero workload exit to its own exit 1, so the
    // probe's code is reported on stdout instead.
    let script = format!("{} 1.1.1.1:80; echo rc=$?", connect.display());
    let out = in_sandbox(helper, Path::new("sh"), &["-c", &script]).reliable_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    anyhow::ensure!(
        stdout.lines().any(|l| l == "rc=3"),
        "egress was not refused for lack of a route: {stdout:?}"
    );
    Ok(())
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let helper = sibling("sbx-helper")?;
    let connect = sibling("connect_tester")?;
    let port_tester = sibling("port_collision_tester")?;
    let results = [
        (
            "host_loopback_unreachable",
            host_loopback_unreachable(&helper, &connect),
        ),
        (
            "same_port_illusion",
            same_port_illusion(&helper, &port_tester),
        ),
        ("no_egress_route", no_egress_route(&helper, &connect)),
    ];
    let mut failed = 0;
    for (name, result) in &results {
        match result {
            Ok(()) => info!(test = name, "PASS"),
            Err(e) => {
                error!(test = name, error = %e, "FAIL");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
    info!("all network enforcement tests passed");
    Ok(())
}
