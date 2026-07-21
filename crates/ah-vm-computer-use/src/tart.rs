// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS host helper: launch `tart run <vm> --vnc-experimental` and parse the
//! `vnc://…` endpoint it prints on stdout.
//!
//! This is **host-gated** — it shells out to the `tart` binary and is only
//! compiled on macOS. The URL-scraping logic is factored into
//! [`extract_vnc_url`] / [`parse_vnc_endpoint`] so it is unit-testable without
//! a hypervisor.

use crate::error::{Result, RfbError};
use crate::url::VncUrl;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// A running `tart` VM together with its parsed VNC endpoint.
///
/// The [`Child`] is retained so the caller controls the VM's lifetime; dropping
/// it does not stop the VM, so callers should `kill`/`wait` as appropriate.
pub struct TartVnc {
    /// The `tart run` child process.
    pub child: Child,
    /// The parsed `vnc://…` endpoint the VM is serving.
    pub url: VncUrl,
}

/// Find a `vnc://…` token anywhere in a line of `tart` output.
///
/// Returns the URL slice (terminated by whitespace) if present.
pub fn extract_vnc_url(line: &str) -> Option<&str> {
    let start = line.find("vnc://")?;
    let rest = &line[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Scan multi-line `tart` output for the first `vnc://…` endpoint and parse it.
pub fn parse_vnc_endpoint(output: &str) -> Result<VncUrl> {
    output
        .lines()
        .find_map(extract_vnc_url)
        .ok_or_else(|| RfbError::Tart("no `vnc://` endpoint found in tart output".into()))
        .and_then(VncUrl::parse)
}

/// Launch `tart run <vm_name> --vnc-experimental` and return once the VNC
/// endpoint has been printed and parsed.
///
/// The child process keeps running (serving the VM); the caller owns it via
/// [`TartVnc::child`].
pub fn run_vnc(vm_name: &str) -> Result<TartVnc> {
    let mut child = Command::new("tart")
        .arg("run")
        .arg(vm_name)
        .arg("--vnc-experimental")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RfbError::Tart(format!("failed to spawn `tart run {vm_name}`: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RfbError::Tart("tart child produced no stdout pipe".into()))?;

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| RfbError::Tart(format!("reading tart stdout: {e}")))?;
        if n == 0 {
            // EOF before any endpoint — reap and report.
            let _ = child.kill();
            let status = child.wait();
            return Err(RfbError::Tart(format!(
                "tart exited before printing a vnc:// endpoint (status: {status:?})"
            )));
        }
        if let Some(url) = extract_vnc_url(&line) {
            let parsed = VncUrl::parse(url)?;
            return Ok(TartVnc { child, url: parsed });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_url_from_noisy_line() {
        let line = "  VNC server started at vnc://:secret@127.0.0.1:5901 (experimental)";
        assert_eq!(extract_vnc_url(line), Some("vnc://:secret@127.0.0.1:5901"));
    }

    #[test]
    fn extracts_url_at_end_of_line() {
        assert_eq!(
            extract_vnc_url("endpoint: vnc://host:5900"),
            Some("vnc://host:5900")
        );
    }

    #[test]
    fn no_url_returns_none() {
        assert_eq!(extract_vnc_url("booting VM, please wait"), None);
    }

    #[test]
    fn parses_endpoint_from_multiline_output() {
        let output = "\
starting linux VM 'demo'
allocating framebuffer
vnc://:p4ss@127.0.0.1:5902
VM is running";
        let url = parse_vnc_endpoint(output).unwrap();
        assert_eq!(url.host, "127.0.0.1");
        assert_eq!(url.port, 5902);
        assert_eq!(url.password.as_deref(), Some("p4ss"));
    }

    #[test]
    fn missing_endpoint_errors() {
        match parse_vnc_endpoint("no url here\nstill nothing") {
            Err(RfbError::Tart(_)) => {}
            other => panic!("expected Tart error, got {other:?}"),
        }
    }
}
