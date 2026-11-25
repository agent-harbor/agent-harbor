// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A hardened, host-key-pinned SSH target with a streaming stdin/stdout exec.
//!
//! [`crate::SshRemoteExecutor`] serves operator-configured hosts: it honours
//! the user's `~/.ssh/config`, can disable host-key checking for tests, and
//! buffers a command's output with no standard input. A managed host's
//! session guest (Batch K2c, `specs/Executor-Enrollment.md` §3.1.1, D2) needs
//! the opposite on every point:
//!
//! - **No configuration but ours.** `-F` names the null device, so no
//!   `~/.ssh/config` or system `ssh_config` can add a `ProxyCommand`, a
//!   `LocalCommand`, a forwarding or another identity.
//! - **No forwarding of any kind.** `ClearAllForwardings=yes`,
//!   `ForwardAgent=no`, `ForwardX11=no`, `PermitLocalCommand=no`, no tunnel,
//!   `-T` (no terminal) and `-e none` (no escape character).
//! - **A pinned host key.** The guest's host key is known before the first
//!   connection; it is written to a known-hosts file of its own under a
//!   per-guest alias (`HostKeyAlias`), `StrictHostKeyChecking=yes`, and the
//!   global known-hosts file is the null device.
//! - **One identity.** The key minted for this guest alone (`-i`,
//!   `IdentitiesOnly=yes`), never an agent's.
//! - **A fixed remote argv.** Every remote argument is a plain token (letters,
//!   digits and `/._=-`) checked before anything is spawned; data travels only
//!   on standard input, never through the remote shell.
//!
//! Connections are multiplexed over a ControlMaster socket of the target's own
//! (`ControlMaster=auto`, `ControlPersist`), so the many short calls a session
//! makes reuse one authenticated connection.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::error::{RemoteExecError, Result};

/// The null device the hardened options point configuration files at.
pub fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// One host-key-pinned SSH destination (a session's guest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedSshTarget {
    /// The address `ssh` connects to.
    pub host: String,
    /// The port.
    pub port: u16,
    /// The remote account.
    pub user: String,
    /// The private key minted for this destination alone.
    pub identity_file: PathBuf,
    /// The known-hosts file holding this destination's pinned host key, under
    /// [`Self::host_key_alias`].
    pub known_hosts_file: PathBuf,
    /// The name the pinned host key is recorded under.
    pub host_key_alias: String,
    /// The ControlMaster socket, when connections are multiplexed.
    pub control_path: Option<PathBuf>,
    /// How long `ssh` waits for a connection.
    pub connect_timeout: Duration,
}

/// What a [`PinnedSshTarget::exec_stdio`] call produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdioOutput {
    /// The remote command's exit status (`ssh`'s own 255 for a transport
    /// failure), or `None` when it was killed.
    pub exit_code: Option<i32>,
    /// Everything the remote command wrote to standard output.
    pub stdout: Vec<u8>,
    /// Everything it (or `ssh`) wrote to standard error.
    pub stderr: Vec<u8>,
}

/// Whether `arg` may be sent as a remote argument: a non-empty token of
/// ASCII letters, digits and `/._=-`, which no remote shell splits or
/// expands.
pub fn is_plain_remote_arg(arg: &str) -> bool {
    !arg.is_empty()
        && arg.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'=' | b'-')
        })
}

/// Whether `value` may name the destination's host, user or host-key alias:
/// a plain token ([`is_plain_remote_arg`], plus `:` for an IPv6 address) that
/// does not start with `-`, so `ssh` can never read it as an option.
fn is_plain_destination_part(value: &str) -> bool {
    !value.starts_with('-')
        && !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'=' | b'-' | b':')
        })
}

/// Whether `path` may be handed to `ssh` in an `-o Keyword=value` option or
/// beside `-i`. `ssh` splits an option's value on whitespace (two
/// `UserKnownHostsFile`s, say), honours quotes in it, and expands `%` tokens
/// in these paths, so none of those may appear; nor may a control character.
fn is_plain_option_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '%' | '"' | '\''))
}

impl PinnedSshTarget {
    /// Refuse a destination or a path that `ssh` could read as something else
    /// than what it names (an option, two files, a `%` token).
    fn check_local_parts(&self) -> Result<()> {
        for (what, value) in [
            ("host", self.host.as_str()),
            ("user", self.user.as_str()),
            ("host-key alias", self.host_key_alias.as_str()),
        ] {
            if !is_plain_destination_part(value) {
                return Err(RemoteExecError::InvalidConfig {
                    message: format!("the guest's {what} {value:?} is not a plain token"),
                });
            }
        }
        let paths = [
            Some(("identity file", &self.identity_file)),
            Some(("known-hosts file", &self.known_hosts_file)),
            self.control_path.as_ref().map(|path| ("control socket", path)),
        ];
        for (what, path) in paths.into_iter().flatten() {
            if !is_plain_option_path(path) {
                return Err(RemoteExecError::InvalidConfig {
                    message: format!(
                        "the guest's {what} {} has a character ssh would interpret",
                        path.display()
                    ),
                });
            }
        }
        Ok(())
    }

    /// The `ssh` argument vector for running `remote` on this target, the
    /// hardened options first (see the module documentation).
    ///
    /// # Errors
    ///
    /// A remote argument that is not a plain token ([`is_plain_remote_arg`]),
    /// or a destination or path `ssh` could misread (`check_local_parts`).
    pub fn argv(&self, remote: &[&str]) -> Result<Vec<OsString>> {
        self.check_local_parts()?;
        if remote.is_empty() {
            return Err(RemoteExecError::InvalidConfig {
                message: "a pinned SSH exec needs a remote command".to_string(),
            });
        }
        if let Some(bad) = remote.iter().find(|arg| !is_plain_remote_arg(arg)) {
            return Err(RemoteExecError::InvalidConfig {
                message: format!(
                    "remote argument {bad:?} is not a plain token; data goes on standard input"
                ),
            });
        }
        let null = null_device();
        let mut argv: Vec<OsString> = Vec::new();
        let mut opt = |value: String| {
            argv.push("-o".into());
            argv.push(value.into());
        };
        opt("BatchMode=yes".to_string());
        opt(format!(
            "ConnectTimeout={}",
            self.connect_timeout.as_secs().max(1)
        ));
        opt("IdentitiesOnly=yes".to_string());
        opt("IdentityAgent=none".to_string());
        opt("PasswordAuthentication=no".to_string());
        opt("KbdInteractiveAuthentication=no".to_string());
        opt("PubkeyAuthentication=yes".to_string());
        opt("StrictHostKeyChecking=yes".to_string());
        opt(format!(
            "UserKnownHostsFile={}",
            self.known_hosts_file.display()
        ));
        opt(format!("GlobalKnownHostsFile={null}"));
        opt(format!("HostKeyAlias={}", self.host_key_alias));
        opt("UpdateHostKeys=no".to_string());
        opt("ClearAllForwardings=yes".to_string());
        opt("ForwardAgent=no".to_string());
        opt("ForwardX11=no".to_string());
        opt("PermitLocalCommand=no".to_string());
        opt("Tunnel=no".to_string());
        opt("ProxyCommand=none".to_string());
        opt("ProxyJump=none".to_string());
        opt("RequestTTY=no".to_string());
        opt("SendEnv=-*".to_string());
        match self.control_path.as_ref() {
            Some(path) => {
                opt("ControlMaster=auto".to_string());
                opt(format!("ControlPath={}", path.display()));
                opt("ControlPersist=60".to_string());
            }
            None => opt("ControlMaster=no".to_string()),
        }
        let mut out: Vec<OsString> = vec![
            "-F".into(),
            null.into(),
            "-T".into(),
            "-e".into(),
            "none".into(),
        ];
        out.extend(argv);
        out.push("-i".into());
        out.push(self.identity_file.clone().into_os_string());
        out.push("-p".into());
        out.push(self.port.to_string().into());
        out.push("-l".into());
        out.push(self.user.clone().into());
        out.push(self.host.clone().into());
        out.push("--".into());
        out.extend(remote.iter().map(OsString::from));
        Ok(out)
    }

    /// Spawn `remote` on this target with piped standard input, output and
    /// error, for a caller that streams them itself.
    ///
    /// # Errors
    ///
    /// A refused argument ([`Self::argv`]) or a failure to start `ssh`.
    pub fn spawn_stdio(&self, remote: &[&str]) -> Result<tokio::process::Child> {
        let argv = self.argv(remote)?;
        let mut command = tokio::process::Command::new(crate::ssh::ssh_binary());
        command
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.spawn().map_err(|error| RemoteExecError::CommandFailed {
            stdout: String::new(),
            exit_code: -1,
            stderr: format!("starting ssh: {error}"),
        })
    }

    /// Run `remote` on this target with `input` as its whole standard input
    /// and collect everything it writes, bounded by `timeout` (the remote
    /// command is killed with its `ssh` past it). Standard output is read
    /// while the input is still being written, so neither side can block the
    /// other.
    ///
    /// # Errors
    ///
    /// A refused argument, a failure to start `ssh`, or the timeout.
    pub async fn exec_stdio(
        &self,
        remote: &[&str],
        input: &[u8],
        timeout: Duration,
    ) -> Result<StdioOutput> {
        let mut child = self.spawn_stdio(remote)?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let input = input.to_vec();
        let run = async move {
            let writer = async move {
                let written = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
                drop(stdin);
                written
            };
            let read_out = async {
                let mut buf = Vec::new();
                stdout.read_to_end(&mut buf).await.map(|_| buf)
            };
            let read_err = async {
                let mut buf = Vec::new();
                stderr.read_to_end(&mut buf).await.map(|_| buf)
            };
            let (written, out, err) = tokio::join!(writer, read_out, read_err);
            // A remote command that exits before reading all of its input
            // closes the pipe; its answer is still what it wrote.
            let _ = written;
            let status = child.wait().await;
            (status, out, err)
        };
        match tokio::time::timeout(timeout, run).await {
            Ok((status, out, err)) => Ok(StdioOutput {
                exit_code: status.ok().and_then(|status| status.code()),
                stdout: out.unwrap_or_default(),
                stderr: err.unwrap_or_default(),
            }),
            Err(_) => Err(RemoteExecError::CommandTimeout(timeout)),
        }
    }

    /// Stop this target's ControlMaster, if it has one (best effort).
    pub async fn stop_control_master(&self) {
        let Some(path) = self.control_path.as_ref() else {
            return;
        };
        if !path.exists() || self.check_local_parts().is_err() {
            return;
        }
        let _ = tokio::process::Command::new(crate::ssh::ssh_binary())
            .args(["-F", null_device(), "-o"])
            .arg(format!("ControlPath={}", path.display()))
            .args(["-O", "exit", "-p"])
            .arg(self.port.to_string())
            .args(["-l", &self.user, &self.host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = std::fs::remove_file(path);
    }
}

/// Write a known-hosts file at `path` that pins `public_key` (an OpenSSH
/// public key line, `<type> <base64> [comment]`) under `alias`.
///
/// # Errors
///
/// A malformed key line or a write failure.
pub fn write_pinned_known_hosts(path: &Path, alias: &str, public_key: &str) -> Result<()> {
    let mut fields = public_key.split_whitespace();
    let (Some(kind), Some(key)) = (fields.next(), fields.next()) else {
        return Err(RemoteExecError::InvalidConfig {
            message: "the pinned host key is not an OpenSSH public key line".to_string(),
        });
    };
    if !is_plain_remote_arg(alias) {
        return Err(RemoteExecError::InvalidConfig {
            message: format!("host-key alias {alias:?} is not a plain token"),
        });
    }
    std::fs::write(path, format!("{alias} {kind} {key}\n")).map_err(|error| {
        RemoteExecError::InvalidConfig {
            message: format!("writing {}: {error}", path.display()),
        }
    })
}

/// Mint an ed25519 key pair at `private_key` (and `<private_key>.pub`) with
/// the system `ssh-keygen`, no passphrase. Returns the public key line.
///
/// # Errors
///
/// `ssh-keygen` could not run or failed.
pub async fn mint_ed25519_keypair(private_key: &Path, comment: &str) -> Result<String> {
    let _ = std::fs::remove_file(private_key);
    let public = PathBuf::from(format!("{}.pub", private_key.display()));
    let _ = std::fs::remove_file(&public);
    let output = tokio::process::Command::new(ssh_keygen_program())
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(private_key)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| RemoteExecError::CommandFailed {
            stdout: String::new(),
            exit_code: -1,
            stderr: format!("starting ssh-keygen: {error}"),
        })?;
    if !output.status.success() {
        return Err(RemoteExecError::CommandFailed {
            stdout: String::new(),
            exit_code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    std::fs::read_to_string(&public)
        .map(|line| line.trim().to_string())
        .map_err(|error| RemoteExecError::InvalidConfig {
            message: format!("reading {}: {error}", public.display()),
        })
}

fn ssh_keygen_program() -> OsString {
    ah_proc_contain::server_secrets::var_os("AH_SSH_KEYGEN_BINARY")
        .unwrap_or_else(|| OsString::from("ssh-keygen"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> PinnedSshTarget {
        PinnedSshTarget {
            host: "127.0.0.1".to_string(),
            port: 2222,
            user: "agent".to_string(),
            identity_file: PathBuf::from("/keys/guest"),
            known_hosts_file: PathBuf::from("/keys/known_hosts"),
            host_key_alias: "ah-guest-s1".to_string(),
            control_path: Some(PathBuf::from("/run/cm.sock")),
            connect_timeout: Duration::from_secs(5),
        }
    }

    fn rendered(argv: &[OsString]) -> Vec<String> {
        argv.iter().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_argv_ignores_every_config_file_and_forwards_nothing() {
        let argv = rendered(&target().argv(&["ah", "server", "guest-runner", "call"]).unwrap());
        assert_eq!(&argv[..5], &["-F", null_device(), "-T", "-e", "none"]);
        for required in [
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
            "Tunnel=no",
            "ProxyCommand=none",
            "StrictHostKeyChecking=yes",
            "IdentitiesOnly=yes",
            "IdentityAgent=none",
            "HostKeyAlias=ah-guest-s1",
            "UserKnownHostsFile=/keys/known_hosts",
            "BatchMode=yes",
        ] {
            assert!(
                argv.iter().any(|arg| arg == required),
                "missing {required}: {argv:?}"
            );
        }
        for forbidden in [
            "-L",
            "-R",
            "-D",
            "-A",
            "-X",
            "-Y",
            "-t",
            "StrictHostKeyChecking=no",
        ] {
            assert!(
                !argv.iter().any(|arg| arg == forbidden),
                "{forbidden} in {argv:?}"
            );
        }
        let separator = argv.iter().position(|arg| arg == "--").expect("--");
        assert_eq!(
            &argv[separator + 1..],
            &["ah", "server", "guest-runner", "call"]
        );
    }

    #[test]
    fn a_remote_argument_that_a_shell_would_interpret_is_refused() {
        for bad in ["a b", "$(id)", "x;y", "`id`", "a|b", "", "a'b", "a\nb", "*"] {
            assert!(target().argv(&["ah", bad]).is_err(), "{bad:?}");
        }
        assert!(target().argv(&[]).is_err());
    }

    /// Review of K2c-1: the destination and the paths go to `ssh` as option
    /// values and positional arguments, so a host or user that starts with
    /// `-` (`-oProxyCommand=…`), or a path with whitespace (two known-hosts
    /// files) or a `%` token, is refused before `ssh` is spawned.
    #[test]
    fn a_destination_or_path_ssh_would_misread_is_refused() {
        let remote = ["ah", "server", "guest-runner", "call"];
        let mut ipv6 = target();
        ipv6.host = "::1".to_string();
        assert!(ipv6.argv(&remote).is_ok());
        type Break = Box<dyn Fn(&mut PinnedSshTarget)>;
        let cases: Vec<(&str, Break)> = vec![
            (
                "host option",
                Box::new(|t| t.host = "-oProxyCommand=id".to_string()),
            ),
            ("host space", Box::new(|t| t.host = "a b".to_string())),
            ("user option", Box::new(|t| t.user = "-F/tmp/x".to_string())),
            (
                "alias space",
                Box::new(|t| t.host_key_alias = "a b".to_string()),
            ),
            (
                "alias option",
                Box::new(|t| t.host_key_alias = "-x".to_string()),
            ),
            (
                "known hosts space",
                Box::new(|t| t.known_hosts_file = PathBuf::from("/keys/a /tmp/evil")),
            ),
            (
                "identity token",
                Box::new(|t| t.identity_file = PathBuf::from("/keys/%d/id")),
            ),
            (
                "control quote",
                Box::new(|t| t.control_path = Some(PathBuf::from("/run/\"cm"))),
            ),
            (
                "identity newline",
                Box::new(|t| t.identity_file = PathBuf::from("/keys/a\nb")),
            ),
        ];
        for (case, break_it) in cases {
            let mut bad = target();
            break_it(&mut bad);
            assert!(bad.argv(&remote).is_err(), "{case}: {bad:?}");
        }
    }

    #[test]
    fn a_known_hosts_file_pins_the_key_under_its_alias() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        write_pinned_known_hosts(&path, "ah-guest-s1", "ssh-ed25519 AAAAC3Nza host-comment")
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "ah-guest-s1 ssh-ed25519 AAAAC3Nza\n"
        );
        assert!(write_pinned_known_hosts(&path, "a b", "ssh-ed25519 AAAA").is_err());
        assert!(write_pinned_known_hosts(&path, "alias", "nonsense").is_err());
    }
}
