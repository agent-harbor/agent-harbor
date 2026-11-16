// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private OpenSSH server for tests: throwaway host and client keys in the
//! test's own directory, a free loopback port, killed when dropped.
//!
//! It runs as the test's user (`UsePAM no`, `StrictModes no`), accepts only
//! the client key it generated, and never reads the user's `~/.ssh`: the
//! client configuration it writes names the key, an empty known-hosts file
//! and batch mode. Used by `ah-command-trace-e2e-tests` and, through
//! `#[path]`, by `ah-cli`'s recorded-session tests.
//!
//! [`command_outside_the_session`] starts a program free of the
//! command-trace shim and recorder of an `ah` session the tests run in.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The binaries a [`PrivateSshd`] needs, for a test's skip check.
pub const OPENSSH_BINARIES: [&str; 3] = ["ssh", "sshd", "ssh-keygen"];

pub struct PrivateSshd {
    child: Child,
    /// An `ssh -F` configuration whose host `t` is this server.
    pub client_config: PathBuf,
}

impl PrivateSshd {
    /// Start a server keeping its keys, configuration and log in `dir`.
    pub fn start(dir: &Path) -> Self {
        let keygen = |name: &str| {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(dir.join(name))
                .stdin(Stdio::null())
                .status()
                .expect("run ssh-keygen");
            assert!(status.success(), "ssh-keygen {name}");
        };
        keygen("hostkey");
        keygen("clientkey");
        std::fs::copy(dir.join("clientkey.pub"), dir.join("authorized_keys"))
            .expect("write authorized_keys");

        let port = free_port();
        let sshd_config = dir.join("sshd_config");
        std::fs::write(
            &sshd_config,
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {host}\n\
                 AuthorizedKeysFile {keys}\n\
                 PidFile {pid}\n\
                 UsePAM no\n\
                 StrictModes no\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n",
                host = dir.join("hostkey").display(),
                keys = dir.join("authorized_keys").display(),
                pid = dir.join("sshd.pid").display(),
            ),
        )
        .expect("write sshd_config");
        let client_config = dir.join("ssh_config");
        std::fs::write(
            &client_config,
            format!(
                "Host t\n\
                 HostName 127.0.0.1\n\
                 Port {port}\n\
                 IdentityFile {key}\n\
                 IdentitiesOnly yes\n\
                 BatchMode yes\n\
                 StrictHostKeyChecking no\n\
                 UserKnownHostsFile /dev/null\n\
                 LogLevel ERROR\n",
                key = dir.join("clientkey").display(),
            ),
        )
        .expect("write ssh_config");

        // sshd re-executes itself and insists on an absolute path. It must
        // not inherit a command-trace shim from the environment the tests
        // run in (an agent session's).
        let sshd = find_on_path("sshd").expect("sshd on PATH");
        let log = std::fs::File::create(dir.join("sshd.log")).expect("create sshd.log");
        let child = command_outside_the_session(&sshd, &[])
            .args(["-D", "-e", "-f"])
            .arg(&sshd_config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("start sshd");
        let server = Self {
            child,
            client_config,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                Instant::now() < deadline,
                "sshd did not listen on {port}; log: {}",
                std::fs::read_to_string(dir.join("sshd.log")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        server
    }
}

impl Drop for PrivateSshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A command that runs `program` with `vars` set and without the preload
/// and Agent Harbor variables this process inherited (`LD_PRELOAD`, every
/// `AH_*`), so a test run from inside an `ah` session does not hand that
/// session's command-trace shim and recorder to the program.
///
/// Removing them from the command is not enough: the session's shim is
/// loaded into this process, and its exec and spawn hooks give every child
/// an `LD_PRELOAD` that names it again (the 0.6.16 shim replaces the child's
/// value with its own path). So the command is `env -u … NAME=VALUE …
/// program`: `env` (under the session's shim, when there is one) drops the
/// variables and starts `program` with `execvp`, whose environment no shim
/// rewrites (glibc's `execvp` reaches `execve` inside the C library, where
/// no preloaded hook sees it). Add arguments with [`Command::arg`]; set the program's variables in
/// `vars`, not with [`Command::env`], which would also set them for `env`.
pub fn command_outside_the_session(program: &Path, vars: &[(&str, &OsStr)]) -> Command {
    let mut command = Command::new(find_on_path("env").expect("env on PATH"));
    for (key, _) in std::env::vars_os() {
        let Some(key) = key.to_str() else { continue };
        if key == "LD_PRELOAD" || key.starts_with("AH_") {
            command.arg("-u").arg(key).env_remove(key);
        }
    }
    // The test process's own shim would otherwise propagate itself into `env`
    // and from there into the program. A shim that supports the marker
    // (`stackable_hooks::auto_propagation::LEAVE_MARKER`) starts `env` without
    // itself; an older one is stopped by the variable in `env`'s own environment.
    command.env("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION", "1");
    for (key, value) in vars {
        let mut assignment = std::ffi::OsString::from(key);
        assignment.push("=");
        assignment.push(value);
        command.arg(assignment);
    }
    command.arg(program);
    command
}

/// `name` in `PATH`, as `execvp` finds it.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// A free loopback port outside 3001-3100 (kept for local services).
fn free_port() -> u16 {
    loop {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|listener| listener.local_addr())
            .expect("bind a loopback port")
            .port();
        if !(3001..=3100).contains(&port) {
            return port;
        }
    }
}
