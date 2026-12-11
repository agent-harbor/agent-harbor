// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only access to generic-password entries in the OS keyring.
//!
//! Some agents keep their login in the platform keyring rather than in a file
//! under `$HOME`. `agy`, for example, stores it through
//! [zalando/go-keyring](https://github.com/zalando/go-keyring). Importing such a
//! login means reading that entry. This module provides:
//!
//! - [`KeyringReader`], a small injectable trait. Credential resolvers take a
//!   `&dyn KeyringReader`, so unit tests pass a fake and never touch the host
//!   keyring.
//! - [`SystemKeyring`], the real implementation:
//!   - **macOS**: the login Keychain, read through the `security` CLI
//!     ([`SecurityCli`]). go-keyring also reads it this way, and so does the
//!     Claude importer.
//!   - **Linux**: the freedesktop
//!     [Secret Service](https://specifications.freedesktop.org/secret-service/latest/)
//!     over the D-Bus session bus. It never unlocks a locked collection and
//!     never shows a prompt. It reports `Unavailable` when no session bus
//!     exists, or when the service does not answer within
//!     [`SECRET_SERVICE_TIMEOUT`].
//!   - **elsewhere**: always `Unavailable`.
//!
//! # Disabling keyring access
//!
//! When [`DISABLE_OS_KEYRING_ENV`] (`AH_DISABLE_KEYCHAIN_FALLBACK`) is set to
//! any value, [`SystemKeyring`] reads nothing and reports `Unavailable`. The
//! variable predates this module: the Claude importer already honoured it for
//! its macOS Keychain fallback, and test harnesses (the private daemon,
//! review and loop e2e harnesses) already set it. The OS keyring is global to
//! the user's session and a temporary `HOME` cannot isolate it, so every
//! keyring read in AH honours the same switch.
//!
//! A test run (`NEXTEST`, `AH_TEST_HARNESS` or `AH_TEST_SUITE_RUN_ID`) reads
//! nothing either, whether or not its harness set the switch, unless the test
//! opted in with `AH_TEST_OS_KEYRING=1`
//! ([`ah_domain_types::test_harness::os_keyring_refusal`]).
//!
//! Secrets read here are wrapped in [`KeyringSecret`]. Its `Debug` impl
//! redacts the value, so a stray `{:?}` cannot print a token.

use async_trait::async_trait;
use std::fmt;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;

/// Environment variable that disables every OS keyring read made through
/// [`SystemKeyring`] when it is set (to any value).
///
/// The name says "fallback" because it first disabled the Claude importer's
/// Keychain fallback. It now covers every keyring read, including the ones
/// that come first, such as `agy`'s.
pub const DISABLE_OS_KEYRING_ENV: &str = "AH_DISABLE_KEYCHAIN_FALLBACK";

/// How long a Secret Service lookup may take before it is reported as
/// unavailable. A desktop session answers in milliseconds. A bus whose
/// keyring daemon hangs or waits on D-Bus activation must not stall
/// `ah credentials import` or `ah health`.
pub const SECRET_SERVICE_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether [`DISABLE_OS_KEYRING_ENV`] is set in this process's environment.
pub fn os_keyring_disabled() -> bool {
    std::env::var_os(DISABLE_OS_KEYRING_ENV).is_some()
}

/// One generic-password entry, named the way go-keyring and keyring-rs name
/// it: a service and an optional account.
///
/// On macOS these are the Keychain item's service (`-s`) and account (`-a`).
/// On Linux they are the Secret Service item attributes `service` and
/// `username`. go-keyring writes those attribute names, and keyring-rs uses
/// the same convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyringEntry {
    /// The service name (`security -s`, attribute `service`).
    pub service: &'static str,
    /// The account name (`security -a`, attribute `username`). `None`
    /// matches any account, which is how the Claude desktop entry is looked up.
    pub account: Option<&'static str>,
}

impl fmt::Display for KeyringEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.account {
            Some(account) => write!(f, "service \"{}\", account \"{account}\"", self.service),
            None => write!(f, "service \"{}\"", self.service),
        }
    }
}

/// A secret read from the keyring. `Debug` never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyringSecret(String);

impl KeyringSecret {
    /// Wrap a secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Borrow the secret. Callers must not log or display it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for KeyringSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyringSecret(<{} bytes redacted>)", self.0.len())
    }
}

/// The outcome of one keyring lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyringLookup<T> {
    /// The entry exists. `T` is the secret for [`KeyringReader::read_secret`]
    /// and `()` for [`KeyringReader::contains`].
    Found(T),
    /// The keyring answered, and it has no such entry.
    NotFound,
    /// The keyring could not be asked, or could not hand the entry over.
    Unavailable(KeyringUnavailable),
}

/// Why a keyring lookup gave no answer.
///
/// The kind lets a caller tell "there is no keyring at all" from "the keyring
/// exists but did not answer now": a one-shot `agy` launch is refused only for
/// the first (`specs/CLI/direct-launchers.md` § "One-shot launches fail
/// fast"), because a locked or slow keyring may still hold the agent's login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringUnavailable {
    /// What kind of failure it was.
    pub kind: KeyringUnavailableKind,
    /// A secret-free reason, fit for a user-facing message.
    pub reason: String,
}

/// The kinds of [`KeyringUnavailable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringUnavailableKind {
    /// Linux: no D-Bus session bus exists for this process, neither named by
    /// `DBUS_SESSION_BUS_ADDRESS` nor at `$XDG_RUNTIME_DIR/bus`. No program
    /// in the process tree can reach a Secret Service either.
    NoSessionBus,
    /// [`DISABLE_OS_KEYRING_ENV`] is set: Agent Harbor chose not to look. The
    /// agent itself may still read its keyring.
    Disabled,
    /// The entry exists only in a locked collection.
    Locked,
    /// The keyring service did not answer in time.
    Timeout,
    /// This platform has no keyring backend in Agent Harbor.
    Unsupported,
    /// Any other failure (a backend error, an unreadable item).
    Other,
}

impl KeyringUnavailable {
    /// A failure of `kind` with a secret-free `reason`.
    pub fn new(kind: KeyringUnavailableKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for KeyringUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

/// Read-only access to the OS keyring.
///
/// Credential resolvers take this as `&dyn KeyringReader`, so tests can pass
/// an in-memory fake. Implementations must never prompt to unlock a locked
/// keyring. A locked entry is reported as `Unavailable`, with a reason that
/// says so.
#[async_trait]
pub trait KeyringReader: Send + Sync {
    /// Read the secret stored under `entry`.
    async fn read_secret(&self, entry: &KeyringEntry) -> KeyringLookup<KeyringSecret>;

    /// Report whether `entry` exists, without reading its secret.
    ///
    /// This is what diagnostics such as `ah health` use. On macOS, reading a
    /// secret written by another application can show an access dialog, but a
    /// presence check never does.
    async fn contains(&self, entry: &KeyringEntry) -> KeyringLookup<()>;
}

/// The platform's real keyring (see the module docs for each platform's
/// backend), gated by [`DISABLE_OS_KEYRING_ENV`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemKeyring;

#[async_trait]
impl KeyringReader for SystemKeyring {
    async fn read_secret(&self, entry: &KeyringEntry) -> KeyringLookup<KeyringSecret> {
        if let Some(reason) = disabled_reason() {
            return KeyringLookup::Unavailable(reason);
        }
        #[cfg(target_os = "macos")]
        {
            SecurityCli::system().read_secret(entry).await
        }
        #[cfg(target_os = "linux")]
        {
            secret_service_backend::read_secret(entry).await
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = entry;
            KeyringLookup::Unavailable(KeyringUnavailable::new(
                KeyringUnavailableKind::Unsupported,
                UNSUPPORTED_PLATFORM,
            ))
        }
    }

    async fn contains(&self, entry: &KeyringEntry) -> KeyringLookup<()> {
        if let Some(reason) = disabled_reason() {
            return KeyringLookup::Unavailable(reason);
        }
        #[cfg(target_os = "macos")]
        {
            SecurityCli::system().contains(entry).await
        }
        #[cfg(target_os = "linux")]
        {
            secret_service_backend::contains(entry).await
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = entry;
            KeyringLookup::Unavailable(KeyringUnavailable::new(
                KeyringUnavailableKind::Unsupported,
                UNSUPPORTED_PLATFORM,
            ))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const UNSUPPORTED_PLATFORM: &str = "reading the OS keyring is not supported on this platform";

/// Why [`SystemKeyring`] reads nothing: [`DISABLE_OS_KEYRING_ENV`] is set, or
/// this is a test run that did not opt in to the real keyring
/// ([`ah_domain_types::test_harness::os_keyring_refusal`]). Either way the
/// caller falls through to the agent's credential files, as it does on a host
/// with no keyring; a test run must not import the developer's own login.
fn disabled_reason() -> Option<KeyringUnavailable> {
    if os_keyring_disabled() {
        return Some(KeyringUnavailable::new(
            KeyringUnavailableKind::Disabled,
            format!("keyring access is disabled by {DISABLE_OS_KEYRING_ENV}"),
        ));
    }
    ah_domain_types::test_harness::os_keyring_refusal()
        .map(|refusal| KeyringUnavailable::new(KeyringUnavailableKind::Disabled, refusal))
}

/// Prefix go-keyring adds on macOS when it stores a value as base64.
pub const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";
/// Prefix older go-keyring releases add on macOS when they store a value as hex.
pub const GO_KEYRING_HEX_PREFIX: &str = "go-keyring-encoded:";

/// Undo go-keyring's macOS value encoding.
///
/// go-keyring's `security` backend
/// ([keychain_darwin.go](https://github.com/zalando/go-keyring/blob/master/keyring_darwin.go))
/// stores a password as `go-keyring-base64:<base64>` (or, in older releases,
/// as `go-keyring-encoded:<hex>`), so `security -w` can carry arbitrary bytes.
/// When it reads one back, it strips the prefix and decodes it. A value with
/// neither prefix is returned unchanged, trimmed the same way go-keyring trims
/// it. The Linux Secret Service backend stores the raw value, which never
/// starts with either prefix.
///
/// The error is secret-free: it names the encoding, never the value.
pub fn decode_go_keyring_value(raw: &str) -> Result<String, String> {
    use base64::Engine as _;
    let trimmed = raw.trim();
    let decoded = if let Some(encoded) = trimmed.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|_| "value carries the go-keyring base64 prefix but is not valid base64")?
    } else if let Some(encoded) = trimmed.strip_prefix(GO_KEYRING_HEX_PREFIX) {
        hex::decode(encoded.trim())
            .map_err(|_| "value carries the go-keyring hex prefix but is not valid hex")?
    } else {
        return Ok(trimmed.to_string());
    };
    String::from_utf8(decoded).map_err(|_| "decoded go-keyring value is not UTF-8".to_string())
}

/// The macOS `security` CLI as a keyring backend.
///
/// It is compiled on every Unix so its process handling and output parsing
/// can be unit-tested against a fake `security` script on any host. Only
/// macOS selects it as the [`SystemKeyring`] backend.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct SecurityCli {
    program: PathBuf,
}

/// `security`'s exit status for `errSecItemNotFound` ("The specified item
/// could not be found in the keychain.").
#[cfg(unix)]
const SECURITY_ITEM_NOT_FOUND_EXIT: i32 = 44;

/// Variables that inject code or redirect connections into child processes
/// launched inside a recorded session. `security` is a system binary that
/// talks to `securityd` and must run without them.
#[cfg(unix)]
const SECURITY_CLI_SCRUBBED_ENV: &[&str] = &[
    "DYLD_INSERT_LIBRARIES",
    "LD_PRELOAD",
    "AH_CMDTRACE_CONNECT_REDIRECTS",
    "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
    "AH_NODE_CONNECT_REDIRECTS",
    "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG",
    "AH_NODE_CONNECT_REDIRECT_DEBUG",
    "AH_CMDTRACE_CONNECT_REDIRECT_LOG",
    "AH_NODE_CONNECT_REDIRECT_LOG",
];

#[cfg(unix)]
impl SecurityCli {
    /// The system `/usr/bin/security`, called by absolute path as go-keyring
    /// calls it, so a `PATH` entry cannot substitute another program.
    pub fn system() -> Self {
        Self::with_program("/usr/bin/security")
    }

    /// A backend that runs `program` in place of `security` (used by tests).
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// `security find-generic-password -s <service> [-a <account>] [-w]`.
    ///
    /// With `reveal`, the value is returned trimmed of its trailing newline.
    /// Without it, `security` prints only the item's attributes, which needs no
    /// Keychain access approval. `HOME` is pinned to the real user's home,
    /// because a managed session `HOME` would point `security` at an empty
    /// keychain search list.
    pub async fn find_generic_password(
        &self,
        entry: &KeyringEntry,
        reveal: bool,
    ) -> KeyringLookup<Option<KeyringSecret>> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(["find-generic-password", "-s", entry.service]);
        if let Some(account) = entry.account {
            cmd.args(["-a", account]);
        }
        if reveal {
            cmd.arg("-w");
        }
        if let Some(real_home) = ah_core::resolve_real_user_home() {
            cmd.env("HOME", real_home);
        }
        for key in SECURITY_CLI_SCRUBBED_ENV {
            cmd.env_remove(key);
        }
        cmd.stdin(std::process::Stdio::null());
        cmd.kill_on_drop(true);

        let output = match cmd.output().await {
            Ok(output) => output,
            Err(error) => {
                return KeyringLookup::Unavailable(KeyringUnavailable::new(
                    KeyringUnavailableKind::Other,
                    format!("cannot run {}: {error}", self.program.display()),
                ));
            }
        };
        if output.status.success() {
            let secret = reveal.then(|| {
                KeyringSecret::new(
                    String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']),
                )
            });
            return KeyringLookup::Found(secret);
        }
        // stderr carries `security`'s diagnostic, never the password, which
        // only `-w` writes, and only to stdout on success.
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.code() == Some(SECURITY_ITEM_NOT_FOUND_EXIT)
            || stderr.contains("could not be found")
        {
            return KeyringLookup::NotFound;
        }
        let first_line = stderr.lines().next().unwrap_or("").trim();
        KeyringLookup::Unavailable(KeyringUnavailable::new(
            KeyringUnavailableKind::Other,
            format!(
                "{} exited with {}{}",
                self.program.display(),
                output.status,
                if first_line.is_empty() {
                    String::new()
                } else {
                    format!(": {first_line}")
                }
            ),
        ))
    }
}

#[cfg(unix)]
#[async_trait]
impl KeyringReader for SecurityCli {
    async fn read_secret(&self, entry: &KeyringEntry) -> KeyringLookup<KeyringSecret> {
        match self.find_generic_password(entry, true).await {
            KeyringLookup::Found(Some(secret)) => KeyringLookup::Found(secret),
            KeyringLookup::Found(None) => KeyringLookup::Unavailable(KeyringUnavailable::new(
                KeyringUnavailableKind::Other,
                "security returned no value",
            )),
            KeyringLookup::NotFound => KeyringLookup::NotFound,
            KeyringLookup::Unavailable(reason) => KeyringLookup::Unavailable(reason),
        }
    }

    async fn contains(&self, entry: &KeyringEntry) -> KeyringLookup<()> {
        match self.find_generic_password(entry, false).await {
            KeyringLookup::Found(_) => KeyringLookup::Found(()),
            KeyringLookup::NotFound => KeyringLookup::NotFound,
            KeyringLookup::Unavailable(reason) => KeyringLookup::Unavailable(reason),
        }
    }
}

/// The freedesktop Secret Service backend (Linux).
///
/// It follows the
/// [Secret Service API](https://specifications.freedesktop.org/secret-service/latest/):
/// `SearchItems` by attributes, then `GetSecret` on an *unlocked* match. It
/// never calls `Unlock`, so it never shows a prompt. A match that exists only
/// in a locked collection is reported as `Unavailable`, with a reason that
/// asks the user to unlock the keyring.
#[cfg(target_os = "linux")]
mod secret_service_backend {
    use super::{
        KeyringEntry, KeyringLookup, KeyringSecret, KeyringUnavailable, KeyringUnavailableKind,
        SECRET_SERVICE_TIMEOUT,
    };
    use secret_service::{EncryptionType, SecretService};
    use std::collections::HashMap;

    /// What a search found.
    enum Search {
        Unlocked(Option<KeyringSecret>),
        LockedOnly,
        None,
    }

    pub(super) async fn read_secret(entry: &KeyringEntry) -> KeyringLookup<KeyringSecret> {
        match search(entry, true).await {
            Ok(Search::Unlocked(Some(secret))) => KeyringLookup::Found(secret),
            Ok(Search::Unlocked(None)) => KeyringLookup::Unavailable(KeyringUnavailable::new(
                KeyringUnavailableKind::Other,
                "the Secret Service returned no value",
            )),
            Ok(Search::LockedOnly) => KeyringLookup::Unavailable(KeyringUnavailable::new(
                KeyringUnavailableKind::Locked,
                "the keyring entry is in a locked collection; unlock the login keyring and retry",
            )),
            Ok(Search::None) => KeyringLookup::NotFound,
            Err(reason) => KeyringLookup::Unavailable(reason),
        }
    }

    pub(super) async fn contains(entry: &KeyringEntry) -> KeyringLookup<()> {
        match search(entry, false).await {
            Ok(Search::Unlocked(_) | Search::LockedOnly) => KeyringLookup::Found(()),
            Ok(Search::None) => KeyringLookup::NotFound,
            Err(reason) => KeyringLookup::Unavailable(reason),
        }
    }

    async fn search(entry: &KeyringEntry, reveal: bool) -> Result<Search, KeyringUnavailable> {
        // zbus would otherwise fall back to `$XDG_RUNTIME_DIR/bus` and to
        // D-Bus autolaunch. A process without a session bus address (CI,
        // ssh, a sandbox) has no keyring to offer. The same rule
        // `ah-browser-detect` applies.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            return Err(no_session_bus_address());
        }
        match tokio::time::timeout(SECRET_SERVICE_TIMEOUT, search_inner(entry, reveal)).await {
            Ok(result) => result
                .map_err(|reason| KeyringUnavailable::new(KeyringUnavailableKind::Other, reason)),
            Err(_) => Err(KeyringUnavailable::new(
                KeyringUnavailableKind::Timeout,
                format!(
                    "the Secret Service did not answer within {}s",
                    SECRET_SERVICE_TIMEOUT.as_secs()
                ),
            )),
        }
    }

    /// Why a process with no `DBUS_SESSION_BUS_ADDRESS` gets no answer.
    ///
    /// Agent Harbor then does not look, but the agents' own D-Bus clients
    /// fall back to the conventional socket `$XDG_RUNTIME_DIR/bus` (godbus,
    /// which go-keyring and so `agy` use, does). Only when that socket is
    /// missing too is there no session bus for anyone
    /// ([`KeyringUnavailableKind::NoSessionBus`]).
    fn no_session_bus_address() -> KeyringUnavailable {
        let runtime_bus = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(|dir| std::path::PathBuf::from(dir).join("bus"))
            .filter(|socket| socket.exists());
        match runtime_bus {
            None => KeyringUnavailable::new(
                KeyringUnavailableKind::NoSessionBus,
                "no D-Bus session bus (DBUS_SESSION_BUS_ADDRESS is unset and there is no \
                 $XDG_RUNTIME_DIR/bus)",
            ),
            Some(socket) => KeyringUnavailable::new(
                KeyringUnavailableKind::Other,
                format!(
                    "DBUS_SESSION_BUS_ADDRESS is unset; a session bus socket exists at {} but \
                     Agent Harbor does not use it",
                    socket.display()
                ),
            ),
        }
    }

    async fn search_inner(entry: &KeyringEntry, reveal: bool) -> Result<Search, String> {
        // Prefer the encrypted transport session. A service that offers only
        // the `plain` algorithm (allowed by the specification) still works.
        let service = match SecretService::connect(EncryptionType::Dh).await {
            Ok(service) => service,
            Err(dh_error) => {
                SecretService::connect(EncryptionType::Plain).await.map_err(|error| {
                    format!("cannot open a Secret Service session: {error} (encrypted: {dh_error})")
                })?
            }
        };

        let mut attributes = HashMap::from([("service", entry.service)]);
        if let Some(account) = entry.account {
            attributes.insert("username", account);
        }
        let found = service
            .search_items(attributes)
            .await
            .map_err(|error| format!("Secret Service search failed: {error}"))?;

        let Some(item) = found.unlocked.first() else {
            return Ok(if found.locked.is_empty() {
                Search::None
            } else {
                Search::LockedOnly
            });
        };
        if !reveal {
            return Ok(Search::Unlocked(None));
        }
        let bytes = item
            .get_secret()
            .await
            .map_err(|error| format!("cannot read the Secret Service item: {error}"))?;
        let value = String::from_utf8(bytes)
            .map_err(|_| "the Secret Service item is not UTF-8 text".to_string())?;
        Ok(Search::Unlocked(Some(KeyringSecret::new(value))))
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    //! An in-memory [`KeyringReader`] for unit tests.
    //!
    //! Justification for the fake (AGENTS.md "mocks must be justified"): the
    //! real keyring is global to the developer's login session, and a temp
    //! `HOME` cannot isolate it. Reading it would make tests depend on, and
    //! possibly expose, the host's real logins. The fake implements the same
    //! trait the production resolvers consume, so the resolution logic under
    //! test is the production code.

    use super::{
        KeyringEntry, KeyringLookup, KeyringReader, KeyringSecret, KeyringUnavailable,
        KeyringUnavailableKind,
    };
    use async_trait::async_trait;

    /// A keyring holding at most one programmed answer for every entry.
    pub(crate) struct FakeKeyring {
        pub(crate) answer: KeyringLookup<KeyringSecret>,
    }

    impl FakeKeyring {
        pub(crate) fn holding(value: &str) -> Self {
            Self {
                answer: KeyringLookup::Found(KeyringSecret::new(value)),
            }
        }

        pub(crate) fn empty() -> Self {
            Self {
                answer: KeyringLookup::NotFound,
            }
        }

        pub(crate) fn unavailable(reason: &str) -> Self {
            Self::unavailable_as(KeyringUnavailableKind::Other, reason)
        }

        pub(crate) fn unavailable_as(kind: KeyringUnavailableKind, reason: &str) -> Self {
            Self {
                answer: KeyringLookup::Unavailable(KeyringUnavailable::new(kind, reason)),
            }
        }
    }

    #[async_trait]
    impl KeyringReader for FakeKeyring {
        async fn read_secret(&self, _entry: &KeyringEntry) -> KeyringLookup<KeyringSecret> {
            self.answer.clone()
        }

        async fn contains(&self, _entry: &KeyringEntry) -> KeyringLookup<()> {
            match &self.answer {
                KeyringLookup::Found(_) => KeyringLookup::Found(()),
                KeyringLookup::NotFound => KeyringLookup::NotFound,
                KeyringLookup::Unavailable(reason) => KeyringLookup::Unavailable(reason.clone()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: KeyringEntry = KeyringEntry {
        service: "fixture-service",
        account: Some("fixture-account"),
    };

    #[test]
    #[serial_test::parallel(env)]
    fn go_keyring_values_decode() {
        let plain = r#"{"token":{"access_token":"fixture"}}"#;
        assert_eq!(decode_go_keyring_value(plain).as_deref(), Ok(plain));
        assert_eq!(
            decode_go_keyring_value(&format!("  {plain}\n")).as_deref(),
            Ok(plain),
            "go-keyring trims the value it reads"
        );

        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(plain);
        assert_eq!(
            decode_go_keyring_value(&format!("{GO_KEYRING_BASE64_PREFIX}{b64}\n")).as_deref(),
            Ok(plain)
        );
        let hexed = hex::encode(plain);
        assert_eq!(
            decode_go_keyring_value(&format!("{GO_KEYRING_HEX_PREFIX}{hexed}")).as_deref(),
            Ok(plain)
        );

        for bad in [
            format!("{GO_KEYRING_BASE64_PREFIX}not*base64"),
            format!("{GO_KEYRING_HEX_PREFIX}zz"),
        ] {
            let error = decode_go_keyring_value(&bad).expect_err("malformed encoding");
            assert!(
                !error.contains("not*base64") && !error.contains("zz"),
                "the error must not echo the value: {error}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn keyring_secret_debug_is_redacted() {
        let secret = KeyringSecret::new("fixture-secret-value");
        let rendered = format!("{secret:?} {:?}", KeyringLookup::Found(secret.clone()));
        assert!(!rendered.contains("fixture-secret-value"), "{rendered}");
    }

    /// HL11: "no session bus" is reported as its own kind only when no
    /// program could reach one: no `DBUS_SESSION_BUS_ADDRESS` and no
    /// `$XDG_RUNTIME_DIR/bus` socket, which agents' D-Bus clients fall back
    /// to. A one-shot `agy` launch is refused only for that kind, so a socket
    /// Agent Harbor does not use must not be mistaken for it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn no_session_bus_is_reported_only_when_no_bus_exists() {
        use crate::test_support::EnvVarGuard;
        let runtime = tempfile::tempdir().expect("tempdir");
        let _disabled = EnvVarGuard::remove(DISABLE_OS_KEYRING_ENV);
        // The bus below is a stand-in, so this test may pass the test-run
        // refusal and reach the backend's own bus detection.
        let _opted_in =
            EnvVarGuard::set(ah_domain_types::test_harness::AH_TEST_OS_KEYRING_ENV, "1");
        let _address = EnvVarGuard::remove("DBUS_SESSION_BUS_ADDRESS");
        let _runtime = EnvVarGuard::set("XDG_RUNTIME_DIR", runtime.path());

        let kind = |lookup: KeyringLookup<()>| match lookup {
            KeyringLookup::Unavailable(unavailable) => unavailable.kind,
            other => panic!("expected Unavailable, got {other:?}"),
        };
        assert_eq!(
            kind(SystemKeyring.contains(&ENTRY).await),
            KeyringUnavailableKind::NoSessionBus
        );
        std::fs::write(runtime.path().join("bus"), "").expect("stand-in bus socket");
        assert_eq!(
            kind(SystemKeyring.contains(&ENTRY).await),
            KeyringUnavailableKind::Other,
            "a bus socket exists, so an agent may still reach its keyring"
        );
        let _disabled = EnvVarGuard::set(DISABLE_OS_KEYRING_ENV, "1");
        assert_eq!(
            kind(SystemKeyring.contains(&ENTRY).await),
            KeyringUnavailableKind::Disabled
        );
    }

    /// A test run that did not opt in reads nothing from the keyring, even
    /// with the disable switch unset: the caller falls through to the
    /// agent's credential files instead of importing the developer's login.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_test_run_reads_nothing_from_the_keyring_unless_opted_in() {
        use crate::test_support::EnvVarGuard;
        let _disabled = EnvVarGuard::remove(DISABLE_OS_KEYRING_ENV);
        let _marker = EnvVarGuard::set("AH_TEST_HARNESS", "1");
        let _not_opted_in =
            EnvVarGuard::remove(ah_domain_types::test_harness::AH_TEST_OS_KEYRING_ENV);
        match SystemKeyring.read_secret(&ENTRY).await {
            KeyringLookup::Unavailable(unavailable) => {
                assert_eq!(unavailable.kind, KeyringUnavailableKind::Disabled);
                assert!(
                    unavailable.to_string().contains("test run"),
                    "{unavailable}"
                );
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn entry_display_names_service_and_account() {
        assert_eq!(
            ENTRY.to_string(),
            "service \"fixture-service\", account \"fixture-account\""
        );
    }

    /// The `security` backend is driven against a fake `security` script so
    /// its argument vector, exit-code handling and output trimming are tested
    /// on every Unix host without touching a real Keychain. The fake is
    /// justified because the real `security` reads the user's login Keychain.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn security_cli_backend_parses_found_missing_and_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args_log = dir.path().join("args.log");
        let mode_file = dir.path().join("mode");
        let script = dir.path().join("security");
        // The fake answers according to the mode file and records its
        // argument vector so the test can check what was asked.
        ah_test_process_tree::write_executable(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
                 case \"$(cat '{}')\" in\n\
                 found) case \" $* \" in *' -w '*) printf 'fixture-value\\n' ;; \
                 *) printf 'keychain: \"login\"\\n' ;; esac; exit 0 ;;\n\
                 missing) echo 'security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.' >&2; exit 44 ;;\n\
                 *) echo 'security: fixture failure' >&2; exit 1 ;;\n\
                 esac\n",
                args_log.display(),
                mode_file.display()
            ),
        )
        .expect("write fake security");
        let backend = SecurityCli::with_program(&script);

        let run = |mode: &'static str| {
            std::fs::write(&mode_file, mode).expect("write fake security mode");
            let backend = backend.clone();
            async move {
                (
                    backend.read_secret(&ENTRY).await,
                    backend.contains(&ENTRY).await,
                )
            }
        };

        let (read, present) = run("found").await;
        assert_eq!(
            read,
            KeyringLookup::Found(KeyringSecret::new("fixture-value"))
        );
        assert_eq!(present, KeyringLookup::Found(()));

        let (read, present) = run("missing").await;
        assert_eq!(read, KeyringLookup::NotFound);
        assert_eq!(present, KeyringLookup::NotFound);

        let (read, _) = run("broken").await;
        match read {
            KeyringLookup::Unavailable(reason) => {
                assert!(reason.reason.contains("fixture failure"), "{reason}");
                assert_eq!(reason.kind, KeyringUnavailableKind::Other);
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }

        let recorded = std::fs::read_to_string(&args_log).expect("read args log");
        let mut lines = recorded.lines();
        assert_eq!(
            lines.next(),
            Some("find-generic-password -s fixture-service -a fixture-account -w"),
            "read_secret must ask for the value"
        );
        assert_eq!(
            lines.next(),
            Some("find-generic-password -s fixture-service -a fixture-account"),
            "contains must not ask for the value (-w), so macOS shows no access dialog"
        );
    }
}
