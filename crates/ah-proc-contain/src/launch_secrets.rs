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

    /// A pipe holding `values`, closed for writing; the read end closes on exec.
    pub fn open_descriptor(values: &LaunchSecrets) -> io::Result<OwnedFd> {
        let payload = encode(values)?;
        let (read, write) = cloexec_pipe()?;
        File::from(write).write_all(&payload)?;
        Ok(read)
    }

    fn cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0 as RawFd; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe` writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe` succeeded, so each is an open descriptor nothing else owns.
        let pair = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&pair.0, &pair.1] {
            // SAFETY: an open descriptor and a valid command.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(pair)
    }

    /// Have `command`, and only it, inherit `read`, named by [`FD_ENV`]. Keep `read`
    /// open until the command has been spawned, then drop it.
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
    #[test]
    fn a_child_reads_the_descriptor_once() {
        let read = open_descriptor(&both()).unwrap();
        let fd = read.as_raw_fd();
        let mut command = std::process::Command::new("sh");
        command.args(["-c", &format!("cat <&{fd}; echo; cat <&{fd}; echo end")]);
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

    /// A child that asks late, after the serving thread has looked for it and
    /// found nobody several times, is still served: the recorder waits for its
    /// child for as long as `SERVE_TIMEOUT`, not for one look.
    #[test]
    fn a_child_that_asks_late_is_still_served() {
        let path = serve_once(both()).unwrap();
        // The serving thread looks every 20 ms; this is ten looks.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let values = unix::read_socket(&path).expect("served to a child that asked late");
        assert_eq!(values.vault_passphrase.as_deref(), Some("p"));
    }

    #[test]
    fn the_debug_form_says_nothing_of_the_values() {
        let shown = format!("{:?}", both());
        assert!(
            !shown.contains("\"p\"") && !shown.contains("\"t\""),
            "{shown}"
        );
    }

    /// The `Debug` form does say which values are present, and the names of
    /// the shield's variables, so a log line shows what a launch was handed.
    #[test]
    fn the_debug_form_names_what_is_present() {
        let shown = format!("{:?}", both());
        assert!(
            shown.contains("vault_passphrase: true") && shown.contains("platform_token: true"),
            "{shown}"
        );
        assert!(shown.contains("\"AH_SHIELD_SECRET\""), "{shown}");
        assert!(!shown.contains("s2"), "a shield value: {shown}");
        let nothing = format!("{:?}", LaunchSecrets::default());
        assert!(
            nothing.contains("vault_passphrase: false")
                && nothing.contains("platform_token: false")
                && nothing.contains("shield: []"),
            "{nothing}"
        );
    }

    /// Each value alone is something to hand over: only values holding none
    /// of the three are empty.
    #[test]
    fn any_one_value_is_something_to_hand_over() {
        assert!(LaunchSecrets::default().is_empty());
        let one_each = [
            LaunchSecrets {
                vault_passphrase: Some("p".into()),
                ..LaunchSecrets::default()
            },
            LaunchSecrets {
                platform_token: Some("t".into()),
                ..LaunchSecrets::default()
            },
            LaunchSecrets {
                shield: vec![("AH_SHIELD_SECRET".into(), "s".into())],
                ..LaunchSecrets::default()
            },
        ];
        for values in one_each {
            assert!(!values.is_empty(), "{values:?}");
        }
    }

    /// A payload of exactly the limit is handed over intact, read through the
    /// descriptor as a launch inherits it (close-on-exec cleared, as
    /// [`attach_descriptor`] leaves it in the child); one byte more is refused
    /// before anything is written.
    #[test]
    fn a_payload_of_exactly_the_limit_is_handed_over_and_one_byte_more_is_refused() {
        use std::os::fd::IntoRawFd;
        let with_passphrase_of = |length: usize| LaunchSecrets {
            vault_passphrase: Some("p".repeat(length)),
            ..LaunchSecrets::default()
        };
        let overhead = serde_json::to_vec(&with_passphrase_of(0)).unwrap().len();
        let at_limit = with_passphrase_of(MAX_PAYLOAD_BYTES - overhead);
        assert_eq!(
            serde_json::to_vec(&at_limit).unwrap().len(),
            MAX_PAYLOAD_BYTES,
            "the payload is exactly the limit"
        );
        let fd = open_descriptor(&at_limit)
            .expect("a payload of exactly the limit")
            .into_raw_fd();
        // SAFETY: `fd` is the open read end this test now owns; clearing its
        // close-on-exec flag is what the launch's `pre_exec` does.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        // `read_descriptor` takes the descriptor over and closes it.
        let received = unix::read_descriptor(&fd.to_string()).expect("the inherited pipe is read");
        assert_eq!(received.vault_passphrase, at_limit.vault_passphrase);

        let refused = open_descriptor(&with_passphrase_of(MAX_PAYLOAD_BYTES - overhead + 1))
            .expect_err("one byte over the limit");
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::InvalidInput,
            "{refused}"
        );
    }

    /// The server holds something worth asking about as soon as it holds any
    /// one value a launch can need: the passphrase, the token or one of the
    /// shield's variables.
    #[test]
    #[serial_test::serial]
    fn any_one_value_the_server_holds_is_worth_asking_about() {
        for name in [
            "AH_VAULT_PASSPHRASE",
            "AH_PLATFORM_TOKEN",
            "AH_SHIELD_SECRET",
        ] {
            // SAFETY: serialized against the other tests in this binary that
            // change the environment, as `only_what_the_launch_needs_is_handed_over` is.
            unsafe { std::env::set_var(name, "v") };
            let holds = LaunchSecrets::server_holds_any();
            // SAFETY: as above.
            unsafe { std::env::remove_var(name) };
            assert!(holds, "with {name} set, the server holds nothing");
        }
    }

    /// What a launch is handed through the inherited descriptor is read at
    /// start: [`held`] answers it from then on, and the variable that named
    /// the descriptor is gone, so nothing this process starts inherits it.
    /// This is the only test in this binary that sets what [`held`] answers.
    #[test]
    #[serial_test::serial]
    fn the_values_handed_at_start_are_held_and_their_variable_removed() {
        use std::os::fd::IntoRawFd;
        let fd = open_descriptor(&both()).unwrap().into_raw_fd();
        // SAFETY: `serial` with this module's other tests that change the
        // environment; no other test in this binary reads or changes `FD_ENV`.
        unsafe { std::env::set_var(FD_ENV, fd.to_string()) };
        take_at_process_start();
        // Looked for in the whole environment rather than read with
        // `env::var_os`: the read scan of
        // `server_secrets::tests::every_server_secret_read_goes_through_the_snapshot`
        // does not recognise this module's `cfg(all(test, unix))` as a test
        // module's, and would count such a read as a production one.
        assert!(
            std::env::vars_os().all(|(name, _)| name != FD_ENV),
            "the variable was left in place"
        );
        let held = held().expect("the values handed over are held");
        assert_eq!(held.vault_passphrase.as_deref(), Some("p"));
        assert_eq!(held.platform_token.as_deref(), Some("t"));
        assert_eq!(held.shield_value("AH_SHIELD_SECRET"), Some("s\u{1f}s2"));
    }
}
