// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The values to mask reach a running `raw-tls-mitm-launch` through
//! `--shield-secrets-file` and nowhere a process of the same user can read: its
//! `/proc/<pid>/cmdline` and `environ`, and the child's, hold none, and the file is
//! gone once the proxy has started. A file the proxy cannot remove stops it from
//! starting, and one it was handed in a command line that does not parse is
//! removed all the same. The real binary and a real child (`sleep`); no mock. The
//! command-trace shim is an empty file (see `proxy_command`).

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const VALUE: &str = "shield-secret-value-in-a-file-7c1f";

/// Every process descended from `pid`, read from `/proc/<pid>/stat`.
fn children_of(pid: u32) -> Vec<u32> {
    let mut parents = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(id) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(ppid) = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1))
        else {
            continue;
        };
        if let Ok(ppid) = ppid.parse::<u32>() {
            parents.push((id, ppid));
        }
    }
    let mut found = vec![pid];
    let mut i = 0;
    while i < found.len() {
        let current = found[i];
        found.extend(parents.iter().filter(|(_, ppid)| *ppid == current).map(|(id, _)| *id));
        i += 1;
    }
    found.remove(0);
    found
}

/// A secrets file holding [`VALUE`], in a fresh 0700 `ah-shield-*` directory, as
/// `ah` writes it.
fn secrets_file(work: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = work.join("ah-shield-test");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = dir.join("secrets.json");
    std::fs::write(&file, format!(r#"["{VALUE}"]"#)).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    (dir, file)
}

/// `raw-tls-mitm-launch` with `file` as its secrets file, `extra` before the
/// child, and `sleep <child_seconds>` as the child.
fn proxy_command(
    work: &std::path::Path,
    file: &std::path::Path,
    extra: &[&str],
    child_seconds: u64,
) -> Command {
    let shim = work.join("no-shim.so");
    std::fs::write(&shim, b"").unwrap();
    let mut proxy = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    proxy
        .args(["raw-tls-mitm-launch", "--origin", "127.0.0.1:8443"])
        .args(["--route", "api.example.invalid=https://127.0.0.1:9"])
        .arg("--out-dir")
        .arg(work.join("out"))
        // No command-trace shim is built for this crate's tests, and none is
        // needed: an empty file stands in, which the loader ignores, and the
        // child is `sleep`.
        .arg("--shim")
        .arg(&shim)
        .args(["--secret-shield-mode", "on", "--shield-secrets-file"])
        .arg(file)
        .args(extra)
        .args(["--", "sleep"])
        .arg(child_seconds.to_string())
        .env_remove("AH_THIRD_PARTY_GRANT")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    proxy
}

/// Wait for `proxy` to exit within `limit`, returning its status and stderr.
fn exit_of(proxy: &mut std::process::Child, limit: Duration) -> (std::process::ExitStatus, String) {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = proxy.try_wait().unwrap() {
            let mut err = String::new();
            std::io::Read::read_to_string(proxy.stderr.as_mut().unwrap(), &mut err).unwrap();
            return (status, err);
        }
        if Instant::now() >= deadline {
            let _ = proxy.kill();
            let _ = proxy.wait();
            panic!("the proxy did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_values_to_mask_are_on_no_command_line_and_in_no_environment() {
    // The child outlives every wait below (each bounded well under it), so a
    // proxy that is still running is never mistaken for one whose child ended.
    const CHILD_SECONDS: u64 = 60;
    let work = tempfile::tempdir().unwrap();
    let (dir, file) = secrets_file(work.path());
    let mut proxy = proxy_command(work.path(), &file, &[], CHILD_SECONDS)
        .spawn()
        .expect("the proxy runs");
    let pid = proxy.id();

    // Started: the child runs. The proxy takes the file before it starts the
    // child, so the file's absence is checked once the child is seen.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut child = None;
    while Instant::now() < deadline {
        child = children_of(pid).into_iter().next();
        if child.is_some() {
            break;
        }
        if let Some(status) = proxy.try_wait().unwrap() {
            let mut err = String::new();
            std::io::Read::read_to_string(proxy.stderr.as_mut().unwrap(), &mut err).unwrap();
            panic!("the proxy ended before its child ran: {status}: {err}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(child) = child else {
        let _ = proxy.kill();
        let _ = proxy.wait();
        panic!("vacuity guard: the proxy started no child within 20 s");
    };
    // A short, bounded wait: the file is removed before the child is spawned, so
    // this only absorbs scheduling, and it ends long before the child does.
    let removed_by = Instant::now() + Duration::from_secs(5);
    while (file.exists() || dir.exists()) && Instant::now() < removed_by {
        std::thread::sleep(Duration::from_millis(50));
    }
    let kept = file.exists() || dir.exists();

    let mut seen = Vec::new();
    let mut processes = vec![pid];
    processes.extend(children_of(pid));
    for process in processes {
        for part in ["cmdline", "environ"] {
            let Ok(bytes) = std::fs::read(format!("/proc/{process}/{part}")) else {
                continue;
            };
            if String::from_utf8_lossy(&bytes).contains(VALUE) {
                seen.push(format!("{process}/{part}"));
            }
        }
    }
    let _ = proxy.kill();
    let _ = proxy.wait();
    let _ = Command::new("kill").arg(child.to_string()).status();
    assert!(
        !kept,
        "the secrets file was not removed: {file:?} exists {}, {dir:?} exists {}, while the proxy's child runs",
        file.exists(),
        dir.exists()
    );
    assert!(seen.is_empty(), "a value to mask is readable in {seen:?}");
}

/// A secrets file the proxy cannot remove (its directory is read-only, 0500)
/// stops the proxy from starting: it exits with an error that names the file,
/// and never starts the child, rather than running with the values on disk.
#[test]
fn a_secrets_file_the_proxy_cannot_remove_stops_it_from_starting() {
    let work = tempfile::tempdir().unwrap();
    let (dir, file) = secrets_file(work.path());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut proxy = proxy_command(work.path(), &file, &[], 60).spawn().expect("the proxy runs");
    let pid = proxy.id();
    // Until it exits, or until it starts its child, which a proxy that went on
    // without removing the file does at once.
    let mut started = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && started.is_empty() && proxy.try_wait().unwrap().is_none() {
        started.extend(children_of(pid));
        std::thread::sleep(Duration::from_millis(20));
    }
    let still_there = file.exists();
    for child in &started {
        let _ = Command::new("kill").arg(child.to_string()).status();
    }
    let running = proxy.try_wait().unwrap().is_none();
    if running {
        let _ = proxy.kill();
    }
    let (status, err) = exit_of(&mut proxy, Duration::from_secs(5));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        still_there,
        "vacuity guard: the file really could not be removed"
    );
    assert!(
        !running && started.is_empty(),
        "the proxy started with its secrets file left behind (child {started:?}): {err}"
    );
    assert!(
        !status.success(),
        "the proxy exited 0 with its secrets file left behind: {err}"
    );
    assert!(
        err.contains("could not remove the shield's secrets file"),
        "the proxy's error names the removal: {err}"
    );
    assert!(!err.contains(VALUE), "the error names no value: {err}");
}

/// A command line that does not parse ends the proxy before it takes its secrets
/// file; the file `ah` wrote for it is removed all the same.
#[test]
fn a_secrets_file_on_a_command_line_that_does_not_parse_is_removed() {
    let work = tempfile::tempdir().unwrap();
    let (dir, file) = secrets_file(work.path());
    let mut proxy = proxy_command(work.path(), &file, &["--no-such-flag-anywhere"], 60)
        .spawn()
        .expect("the proxy runs");
    let (status, err) = exit_of(&mut proxy, Duration::from_secs(20));
    assert!(
        !status.success(),
        "vacuity guard: the command line was refused: {err}"
    );
    assert!(
        err.contains("--no-such-flag-anywhere"),
        "vacuity guard: refused for the flag: {err}"
    );
    assert!(
        !file.exists() && !dir.exists(),
        "the secrets file was not removed: {file:?} exists {}, {dir:?} exists {}",
        file.exists(),
        dir.exists()
    );
}
