// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a server-launched `ah agent start` needs that the server's scrub takes
//! away: the vault passphrase, when the launch's effective Extension set declares
//! credentials, the platform token, when it holds a paid Extension, and the secret
//! shield's values ([`SHIELD_ENV_VARS`]), when the launch shields secrets. The
//! shield's values are what the agent must never see; the launch moves them to its
//! `llm-api-proxy`'s secrets file. Before, they stayed in the server's environment
//! for every child to inherit, the plugin host and the server's Git included.
//!
//! The server writes them to a pipe and hands the read end to the launch as an
//! inherited descriptor named by [`FD_ENV`]; a launch that needs nothing gets no
//! descriptor at all. Each `ah` process reads it first thing in `main`, closes it,
//! removes the variable and holds the values in memory, so nothing it starts
//! afterwards can inherit either, and they are never put in an environment.
//!
//! `ah agent record` sits between the server and the agent launcher, and its PTY
//! child starts with every descriptor above stderr closed (portable-pty,
//! `close_random_fds`), so that one hop has no inherited descriptor to use. There
//! the recorder serves the values once over a socket named by [`SOCKET_ENV`] (on
//! Linux an abstract one, so nothing is left on disk; elsewhere in a fresh
//! owner-only directory): the launcher connects before it starts anything, and the
//! socket refuses a connection from another user.
//!
//! A person running `ah agent start` directly is not involved: the environment
//! unlock keeps working. Not available on Windows, where a launch that needs these
//! values fails at the unlock or the entitlement check, with the reason.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The systemd credential `ah` unlocks the vault with
/// (`ah_cli::credentials::vault_unlock`).
pub const VAULT_CREDENTIAL_NAME: &str = "agent-harbor.vault-passphrase";

/// The secret shield's variables: the values to mask (`AH_SHIELD_SECRET`), the
/// files they are read from (`AH_SHIELD_FROM`) and the variables that hold them
/// (`AH_SHIELD_ENV`), each a list separated by U+001F. A server holding them hands
/// them to a launch that shields secrets, and to nothing else.
pub const SHIELD_ENV_VARS: [&str; 3] = ["AH_SHIELD_SECRET", "AH_SHIELD_FROM", "AH_SHIELD_ENV"];

/// Names the inherited descriptor. Not a secret: a number.
pub const FD_ENV: &str = "AH_LAUNCH_SECRETS_FD";
/// Names the recorder's one-shot socket. Not a secret: a path.
pub const SOCKET_ENV: &str = "AH_LAUNCH_SECRETS_SOCKET";
/// More than any passphrase and token, and less than a pipe's buffer, so writing
/// the whole payload before the child starts cannot block.
#[cfg(unix)]
const MAX_PAYLOAD_BYTES: usize = 32 * 1024;

/// The values of one launch.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct LaunchSecrets {
    /// The vault passphrase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_passphrase: Option<String>,
    /// The platform API's bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_token: Option<String>,
    /// The secret shield's variables this server holds, as (name, value), each
    /// name one of [`SHIELD_ENV_VARS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shield: Vec<(String, String)>,
}

impl std::fmt::Debug for LaunchSecrets {
    /// Says which are present and never what they are.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchSecrets")
            .field("vault_passphrase", &self.vault_passphrase.is_some())
            .field("platform_token", &self.platform_token.is_some())
            .field(
                "shield",
                &self.shield.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl LaunchSecrets {
    /// What this server holds of `needs`, read from its own environment the way a
    /// person's `ah` reads them: the passphrase from `AH_VAULT_PASSPHRASE`, its
    /// `_FILE`, or the systemd credential; the token from `AH_PLATFORM_TOKEN`.
    /// Read through [`crate::server_secrets::var`]: a server took these out of
    /// its environment at start-up and holds them there.
    pub fn from_server_environment(needs: LaunchSecretNeeds) -> Self {
        use crate::server_secrets::{var, var_os};
        fn non_empty(value: Option<String>) -> Option<String> {
            value
                .map(|value| value.trim_end_matches(['\n', '\r']).to_string())
                .filter(|value| !value.is_empty())
        }
        let file = |path: std::path::PathBuf| std::fs::read_to_string(path).ok();
        Self {
            vault_passphrase: needs
                .vault_passphrase
                .then(|| {
                    non_empty(var("AH_VAULT_PASSPHRASE").ok())
                        .or_else(|| {
                            non_empty(
                                var_os("AH_VAULT_PASSPHRASE_FILE")
                                    .and_then(|path| file(path.into())),
                            )
                        })
                        .or_else(|| {
                            non_empty(var_os("CREDENTIALS_DIRECTORY").and_then(|dir| {
                                file(std::path::Path::new(&dir).join(VAULT_CREDENTIAL_NAME))
                            }))
                        })
                })
                .flatten(),
            platform_token: needs
                .platform_token
                .then(|| non_empty(var("AH_PLATFORM_TOKEN").ok()))
                .flatten(),
            shield: if needs.shield {
                SHIELD_ENV_VARS
                    .iter()
                    .filter_map(|name| {
                        var(name)
                            .ok()
                            .filter(|value| !value.is_empty())
                            .map(|value| ((*name).to_string(), value))
                    })
                    .collect()
            } else {
                Vec::new()
            },
        }
    }

    /// The value of the shield variable `name`, if it was handed over.
    pub fn shield_value(&self, name: &str) -> Option<&str> {
        self.shield
            .iter()
            .find(|(held, _)| held == name)
            .map(|(_, value)| value.as_str())
    }

    /// Whether this server holds anything it could hand over, so whether it is
    /// worth asking what a launch needs.
    pub fn server_holds_any() -> bool {
        !Self::from_server_environment(LaunchSecretNeeds {
            vault_passphrase: true,
            platform_token: true,
            shield: true,
        })
        .is_empty()
    }

    /// Whether there is nothing to hand over.
    pub fn is_empty(&self) -> bool {
        self.vault_passphrase.is_none() && self.platform_token.is_none() && self.shield.is_empty()
    }
}

/// What a launch needs, as `ah agent start --print-launch-secret-needs` reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSecretNeeds {
    /// The effective set declares credentials.
    pub vault_passphrase: bool,
    /// The effective set holds a paid Extension.
    pub platform_token: bool,
    /// The launch shields secrets (`AH_SECRET_SHIELD_MODE` is `on` or `strict`),
    /// so its proxy needs the values to mask. Absent from an older `ah`'s answer.
    #[serde(default)]
    pub shield: bool,
}

static HELD: OnceLock<LaunchSecrets> = OnceLock::new();

/// The values this process received, if any.
pub fn held() -> Option<&'static LaunchSecrets> {
    HELD.get()
}

/// Read and close what this process was handed, and remove the variables that
/// name it. Call it first thing in `main`, while the process has one thread and
/// has started nothing. Failing to read is reported and leaves nothing held: the
/// launch then fails at the unlock with the reason.
pub fn take_at_process_start() {
    #[cfg(unix)]
    {
        let fd = crate::server_secrets::var(FD_ENV).ok();
        let socket = crate::server_secrets::var_os(SOCKET_ENV);
        if fd.is_none() && socket.is_none() {
            return;
        }
        // SAFETY: the caller is `main` before any thread exists.
        unsafe {
            std::env::remove_var(FD_ENV);
            std::env::remove_var(SOCKET_ENV);
        }
        use std::io::Write as _;
        let read = match (fd, socket) {
            (Some(fd), _) => unix::read_descriptor(&fd),
            (None, Some(path)) => unix::read_socket(std::path::Path::new(&path)),
            (None, None) => return,
        };
        match read {
            Ok(values) => {
                let _ = HELD.set(values);
            }
            // Logging is not set up yet this early in `main`, so the failure goes
            // to stderr, through `Write` so that a closed stderr is not a panic
            // (specs/Logging-Guidelines.md, "Before logging is initialized").
            Err(error) => {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "agent harbor: reading the launch's secrets failed: {error}"
                );
            }
        }
    }
}

/// Hand what this process holds to a re-run of itself: a launch that relaunches
/// into a scope, a branch view or another account starts over and reads it again.
/// Keep what this returns until the command has been spawned, then drop it, so the
/// read end closes in this process.
#[cfg(unix)]
pub fn hand_to_rerun(
    command: &mut std::process::Command,
) -> std::io::Result<Option<std::os::fd::OwnedFd>> {
    let Some(values) = held() else {
        return Ok(None);
    };
    let read = open_descriptor(values)?;
    attach_descriptor(command, &read);
    Ok(Some(read))
}

#[cfg(unix)]
pub use unix::{attach_descriptor, open_descriptor, serve_once};

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::FileTypeExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::{FD_ENV, LaunchSecrets, MAX_PAYLOAD_BYTES};

    fn encode(values: &LaunchSecrets) -> io::Result<Vec<u8>> {
        let payload = serde_json::to_vec(values)?;
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the launch's secrets are larger than the limit",
            ));
        }
        Ok(payload)
    }

    fn decode(reader: impl Read) -> io::Result<LaunchSecrets> {
        let mut payload = Vec::new();
        reader.take(MAX_PAYLOAD_BYTES as u64 + 1).read_to_end(&mut payload)?;
        Ok(serde_json::from_slice(&payload)?)
    }

    /// A pipe holding `values`, closed for writing. Both ends are close-on-exec
    /// from the moment they exist, on every platform
    /// ([`crate::cloexec::secret_pipe`], #666): a child another thread forks
    /// while this runs cannot keep the read end across its `exec` and read the
    /// values written after. Only a command [`attach_descriptor`] names
    /// inherits it, in its own child.
    pub fn open_descriptor(values: &LaunchSecrets) -> io::Result<OwnedFd> {
        let payload = encode(values)?;
        let (read, write) = crate::cloexec::secret_pipe()?;
        write_payload(write, payload)?;
        Ok(read)
    }

    /// Write `payload` into the pipe `write` is the write end of, then close
    /// it. What the pipe cannot hold yet is written by a thread of its own as
    /// the reader takes it: on Apple platforms the secrets pipe is a FIFO,
    /// which holds 8 KiB, less than [`MAX_PAYLOAD_BYTES`]. That thread ends
    /// once the rest is written, or with `EPIPE` once no reader is left (Rust
    /// programs ignore `SIGPIPE`).
    pub(super) fn write_payload(write: OwnedFd, payload: Vec<u8>) -> io::Result<()> {
        use std::os::fd::AsFd as _;
        crate::cloexec::set_nonblocking(write.as_fd(), true)?;
        let mut file = File::from(write);
        let mut written = 0;
        while written < payload.len() {
            match file.write(&payload[written..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        if written == payload.len() {
            return Ok(());
        }
        crate::cloexec::set_nonblocking(file.as_fd(), false)?;
        std::thread::Builder::new().name("launch-secrets".into()).spawn(move || {
            let _ = file.write_all(&payload[written..]);
        })?;
        Ok(())
    }

    /// Have `command`, and only it, inherit `read`, named by [`FD_ENV`]. Keep `read`
    /// open until the command has been spawned, then drop it. The flag that
    /// keeps every other child from inheriting it is cleared in `command`'s own
    /// child, between `fork` and `exec`, and nowhere else.
    pub fn attach_descriptor(command: &mut std::process::Command, read: &OwnedFd) {
        use std::os::unix::process::CommandExt;
        let fd = read.as_raw_fd();
        command.env(FD_ENV, fd.to_string());
        // SAFETY: `fcntl` is async-signal-safe and touches only this child's table.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// Read the pipe the variable names and close it. Anything but a pipe above
    /// stderr is refused, unread: the variable may have come from anywhere.
    pub(super) fn read_descriptor(number: &str) -> io::Result<LaunchSecrets> {
        let fd: RawFd = number
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a descriptor number"))?;
        if fd <= 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a standard descriptor",
            ));
        }
        // SAFETY: querying a number that may not be open is harmless.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: it is open, and this process owns it from here: the variable
        // handed it over, and it is closed when the file drops.
        let file = unsafe { File::from_raw_fd(fd) };
        if !file.metadata()?.file_type().is_fifo() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a pipe"));
        }
        decode(file)
    }

    pub(super) fn read_socket(path: &Path) -> io::Result<LaunchSecrets> {
        decode(crate::private_socket::connect(path)?)
    }

    /// How long a recorder waits for its child to ask.
    const SERVE_TIMEOUT: Duration = Duration::from_secs(120);

    /// Serve `values` once, on a thread of its own, from a socket only this user
    /// may take it from, and return its address for [`SOCKET_ENV`]. On Linux the
    /// socket is abstract, so nothing is left on disk whatever happens to this
    /// process; elsewhere it is in a fresh owner-only directory, removed when the
    /// value has been taken or the wait ends.
    pub fn serve_once(values: LaunchSecrets) -> io::Result<PathBuf> {
        let payload = encode(&values)?;
        let (listener, address, directory) = crate::private_socket::bind("agent-harbor-launch")?;
        listener.set_nonblocking(true)?;
        std::thread::Builder::new().name("launch-secrets".into()).spawn(move || {
            let _directory = directory;
            let deadline = Instant::now() + SERVE_TIMEOUT;
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if crate::private_socket::peer_is_this_user(&stream) {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.write_all(&payload);
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return,
                }
            }
        })?;
        Ok(address)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput as _;
    use std::os::fd::AsRawFd;

    fn both() -> LaunchSecrets {
        LaunchSecrets {
            vault_passphrase: Some("p".into()),
            platform_token: Some("t".into()),
            shield: vec![("AH_SHIELD_SECRET".into(), "s\u{1f}s2".into())],
        }
    }

    /// A real child: it gets the pipe, can read it once, and its own child, spawned
    /// after, has the descriptor neither open nor named.
    ///
    /// The child reads it through `/dev/fd/N`, whatever its number: `sh`
    /// (dash) takes `<&N` only for a single-digit `N`, and the tests running
    /// beside this one decide which number the pipe gets.
    #[test]
    fn a_child_reads_the_descriptor_once() {
        let read = open_descriptor(&both()).unwrap();
        let fd = read.as_raw_fd();
        let mut command = std::process::Command::new("sh");
        command.args([
            "-c",
            &format!("cat /dev/fd/{fd}; echo; cat /dev/fd/{fd}; echo end"),
        ]);
        attach_descriptor(&mut command, &read);
        let output = command.reliable_output().unwrap();
        drop(read);
        let seen = String::from_utf8(output.stdout).unwrap();
        assert!(seen.contains(r#""vault_passphrase":"p""#), "{seen}");
        assert_eq!(seen.matches("vault_passphrase").count(), 1, "{seen}");
    }

    /// Only the command it was attached to inherits it.
    #[cfg(target_os = "linux")]
    #[test]
    fn another_child_does_not_inherit_the_descriptor() {
        let read = open_descriptor(&both()).unwrap();
        let fd = read.as_raw_fd();
        let status = std::process::Command::new("sh")
            .args(["-c", &format!("test ! -e /proc/self/fd/{fd}")])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "a child it was not attached to has descriptor {fd} open"
        );
    }

    /// #666: the secrets pipe is close-on-exec from the moment it exists, so a
    /// child that another thread spawns while this one makes the pipe never
    /// holds it ([`crate::test_inheritance`]). A `pipe` followed by
    /// `fcntl(FD_CLOEXEC)` left a window in which such a child kept the read
    /// end across its `exec`, and could read the secrets written into it next.
    ///
    /// It runs on macOS too, where the secrets pipe is a FIFO
    /// ([`crate::cloexec::secret_pipe`]) and every other pipe still has the
    /// window: it goes red there when `secret_pipe` returns
    /// [`crate::cloexec::pipe`]'s pipe instead.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    #[serial_test::serial(inheritance_race)]
    fn a_child_another_thread_spawns_never_holds_the_secrets_pipe() {
        const NAME: &str = "a_child_another_thread_spawns_never_holds_the_secrets_pipe";
        crate::test_log::logged(NAME, |log| {
            let values = both();
            crate::test_inheritance::no_child_holds_what_was_made(
                log,
                (module_path!(), NAME),
                "launch-secrets pipes",
                crate::test_inheritance::SPAWNS,
                || Ok(vec![open_descriptor(&values)?]),
            )
        });
    }

    /// A payload larger than the pipe holds (as on Apple platforms, where the
    /// secrets pipe is an 8 KiB FIFO) is all read, in order, then end of file:
    /// what did not fit is written as the reader takes it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_payload_larger_than_the_pipe_is_written_as_it_is_read() {
        use crate::test_log::{ensure, logged};
        use std::io::Read as _;
        logged(
            "a_payload_larger_than_the_pipe_is_written_as_it_is_read",
            |log| {
                let (read, write) = crate::cloexec::pipe(0).map_err(|e| format!("pipe: {e}"))?;
                // SAFETY: an open descriptor and a valid command.
                let capacity = unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
                ensure!(
                    log,
                    capacity == 4096,
                    "the pipe holds 4096 bytes: {capacity}"
                );
                let payload: Vec<u8> =
                    (0..super::MAX_PAYLOAD_BYTES).map(|i| (i % 251) as u8).collect();
                unix::write_payload(write, payload.clone())
                    .map_err(|e| format!("write the payload: {e}"))?;
                let mut seen = Vec::new();
                std::fs::File::from(read)
                    .read_to_end(&mut seen)
                    .map_err(|e| format!("read the payload: {e}"))?;
                ensure!(
                    log,
                    seen == payload,
                    "all {} bytes read, in order, then end of file (read {})",
                    payload.len(),
                    seen.len()
                );
                Ok(())
            },
        );
    }

    #[test]
    fn a_descriptor_that_is_not_a_pipe_is_refused_unread() {
        assert!(unix::read_descriptor("1").is_err());
        assert!(unix::read_descriptor("not-a-number").is_err());
        // A regular file holding a payload that would parse: refused because it
        // is not a pipe, so the type check, not a parse error, is what refuses it.
        use std::io::{Seek, Write};
        use std::os::fd::IntoRawFd;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(serde_json::to_string(&both()).unwrap().as_bytes()).unwrap();
        file.rewind().unwrap();
        let fd = file.into_raw_fd();
        let refused = unix::read_descriptor(&fd.to_string());
        assert!(refused.is_err(), "a regular file was read: {refused:?}");
        assert_eq!(refused.unwrap_err().to_string(), "not a pipe");
    }

    #[test]
    fn a_socket_serves_the_values_once() {
        let path = serve_once(both()).unwrap();
        let values = unix::read_socket(&path).unwrap();
        assert_eq!(values.platform_token.as_deref(), Some("t"));
        assert_eq!(values.shield_value("AH_SHIELD_SECRET"), Some("s\u{1f}s2"));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(unix::read_socket(&path).is_err(), "served twice");
        #[cfg(target_os = "linux")]
        assert!(
            path.to_str().unwrap().starts_with('@'),
            "nothing on disk: {path:?}"
        );
    }

    /// Only what the launch needs leaves the server, and nothing when it needs
    /// nothing. Runs under `ah-cli`'s own process per test (nextest), so setting
    /// the variables here reaches no other test.
    #[test]
    #[serial_test::serial]
    fn only_what_the_launch_needs_is_handed_over() {
        // SAFETY: serialized against the only other reader in this binary.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "p");
            std::env::set_var("AH_PLATFORM_TOKEN", "t");
            std::env::set_var("AH_SHIELD_SECRET", "s");
            std::env::set_var("AH_SHIELD_FROM", "/f");
        }
        let select = |vault_passphrase, platform_token, shield| {
            LaunchSecrets::from_server_environment(LaunchSecretNeeds {
                vault_passphrase,
                platform_token,
                shield,
            })
        };
        assert!(select(false, false, false).is_empty());
        let vault_only = select(true, false, false);
        assert_eq!(vault_only.vault_passphrase.as_deref(), Some("p"));
        assert!(vault_only.platform_token.is_none());
        assert!(vault_only.shield.is_empty());
        let token_only = select(false, true, false);
        assert!(token_only.vault_passphrase.is_none());
        assert_eq!(token_only.platform_token.as_deref(), Some("t"));
        // The shield's values go only to a launch that shields secrets.
        let shield_only = select(false, false, true);
        assert!(shield_only.vault_passphrase.is_none() && shield_only.platform_token.is_none());
        assert_eq!(shield_only.shield_value("AH_SHIELD_SECRET"), Some("s"));
        assert_eq!(shield_only.shield_value("AH_SHIELD_FROM"), Some("/f"));
        assert_eq!(shield_only.shield_value("AH_SHIELD_ENV"), None);
        assert!(
            !format!("{shield_only:?}").contains("/f"),
            "Debug names, never values"
        );
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_PLATFORM_TOKEN");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SHIELD_FROM");
        }
    }

    /// A process of another user is refused, and the value is still there for this
    /// one. The other user is a subordinate uid in a user namespace
    /// (`unshare --map-users=auto`, which needs `newuidmap` and an `/etc/subuid`
    /// range); where that is unavailable the test says so and checks nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn another_users_process_is_not_served() {
        let path = serve_once(both()).unwrap();
        let name = path.to_str().unwrap().strip_prefix('@').unwrap().to_string();
        let probe = std::process::Command::new("unshare")
            .args(["--user", "--map-users=auto", "--map-groups=auto"])
            .args(["--setuid", "1", "--setgid", "1", "--", "id", "-u"])
            .reliable_output();
        let Some(probe) = probe.ok().filter(|output| output.status.success()) else {
            ci_skip_tracker::record_skipped_test(
                "another_users_process_is_not_served",
                "no subordinate uid can be entered here (no newuidmap and /etc/subuid range, \
                 or already inside a user namespace that maps none)",
            );
            return;
        };
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "1");
        let script = format!(
            "import socket\n\
             s = socket.socket(socket.AF_UNIX)\n\
             s.settimeout(3)\n\
             s.connect('\\0{name}')\n\
             print('connected', flush=True)\n\
             try:\n    print('read', repr(s.recv(4096)))\n\
             except Exception as e:\n    print('read', type(e).__name__)\n"
        );
        let stranger = std::process::Command::new("unshare")
            .args(["--user", "--map-users=auto", "--map-groups=auto"])
            .args([
                "--setuid", "1", "--setgid", "1", "--", "python3", "-c", &script,
            ])
            .reliable_output()
            .unwrap();
        let seen = String::from_utf8_lossy(&stranger.stdout).to_string();
        assert!(
            seen.contains("connected"),
            "vacuity guard: {seen}{}",
            String::from_utf8_lossy(&stranger.stderr)
        );
        assert!(
            !seen.contains("vault_passphrase"),
            "another user was served: {seen}"
        );
        let values = unix::read_socket(&path).expect("still served to this user");
        assert_eq!(values.platform_token.as_deref(), Some("t"));
    }

    #[test]
    fn the_debug_form_says_nothing_of_the_values() {
        let shown = format!("{:?}", both());
        assert!(
            !shown.contains("\"p\"") && !shown.contains("\"t\""),
            "{shown}"
        );
    }
}
