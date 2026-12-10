// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI (agy) agent implementation.

use crate::credential_acquisition::CredentialAcquirer;
use crate::os_keyring::{
    KeyringEntry, KeyringLookup, KeyringReader, KeyringUnavailableKind, SystemKeyring,
    decode_go_keyring_value,
};
use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
};
use async_trait::async_trait;
use regex::Regex;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};
use tracing::{debug, info};

/// Root of everything `agy` persists, relative to a home directory.
///
/// `agy` shares Gemini's home: it stores nothing under `~/.antigravity`
/// (that directory does not exist in any installation). See
/// `docs/research/AntiGravity-Session-File-Format.md`.
pub const AGY_STATE_SUBDIR: &str = ".gemini/antigravity-cli";

/// The data root `agy`'s CLI stack uses without `--app_data_dir`.
pub const AGY_DEFAULT_DATA_ROOT: &str = "antigravity-cli";

/// The other data roots Agent Harbor gives a projected `agy` login: those
/// `--app_data_dir` names that something passes routinely, `antigravity` (the
/// Antigravity app's root, which wrappers such as the dotfiles `ai` pass to
/// share its conversations) and `antigravity-ide` (the Antigravity IDE's).
///
/// `--app_data_dir` moves the CLI stack's whole state root, its login
/// included: `agy` 1.3.5 started with `--app_data_dir=antigravity` reads its
/// token file from `<GEMINI_DIR>/antigravity/antigravity-oauth-token` and
/// asks for a browser sign-in when only the default root's file holds the
/// login (measured with a real stored account, HL13).
pub const AGY_ALTERNATE_DATA_ROOTS: [&str; 2] = ["antigravity", "antigravity-ide"];

/// Every data root a projected `agy` login is written to (the default first).
pub fn projected_data_roots() -> impl Iterator<Item = &'static str> {
    std::iter::once(AGY_DEFAULT_DATA_ROOT).chain(AGY_ALTERNATE_DATA_ROOTS)
}

/// The CLI stack's token file of every [`projected_data_roots`] root,
/// relative to the home directory (the default root's first).
pub fn projected_cli_token_relative_paths() -> Vec<PathBuf> {
    projected_data_roots()
        .map(|root| Path::new(".gemini").join(root).join(AGY_CLI_TOKEN_FILE_NAME))
        .collect()
}

/// The app data directory an `agy` argument vector selects for its CLI
/// stack: the last `--app_data_dir` value ([`app_data_dir_values`], as agy
/// takes it) placed by [`app_data_dir_under_home`], else
/// `.gemini/`[`AGY_DEFAULT_DATA_ROOT`].
pub fn selected_data_root<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> AgyAppDataDir {
    match app_data_dir_values(args).last() {
        Some(value) => app_data_dir_under_home(value),
        None => AgyAppDataDir::UnderHome(Path::new(".gemini").join(AGY_DEFAULT_DATA_ROOT)),
    }
}

/// Whether a stored login projected under a home reaches the app data
/// directory `data_root` ([`selected_data_root`]): one of
/// [`projected_data_roots`] under `.gemini`.
pub fn data_root_is_projected(data_root: &AgyAppDataDir) -> bool {
    match data_root {
        AgyAppDataDir::UnderHome(dir) => {
            projected_data_roots().any(|root| *dir == Path::new(".gemini").join(root))
        }
        AgyAppDataDir::Absolute | AgyAppDataDir::OutsideHome => false,
    }
}

/// The OS keyring entry `agy` stores its login in.
///
/// `agy` uses [zalando/go-keyring](https://github.com/zalando/go-keyring)
/// with service `gemini` and user `antigravity`. That is a Keychain generic
/// password on macOS, and a Secret Service item with attributes
/// `{service: "gemini", username: "antigravity"}` on Linux. The value is the
/// same `StoredToken` JSON that the fallback files hold.
pub const AGY_KEYRING_ENTRY: KeyringEntry = KeyringEntry {
    service: "gemini",
    account: Some("antigravity"),
};

/// The CLI stack's token file, relative to `agy`'s state directory
/// (`<GEMINI_DIR or ~/.gemini>/antigravity-cli`). Older `agy` releases wrote
/// the login here. Current releases write it only when the keyring fails.
pub const AGY_CLI_TOKEN_FILE_NAME: &str = "antigravity-oauth-token";

/// The login / language-server stack's token file, relative to the home
/// directory. That stack ignores `GEMINI_DIR`. Like the CLI file, it is only
/// written when the keyring cannot be used.
pub const AGY_JETSKI_TOKEN_RELATIVE_PATH: &str = ".gemini/jetski-standalone-oauth-token";

/// The `agy` option naming its **app data directory**: the directory, under
/// `$HOME/.gemini`, that holds its login file ([`AGY_CLI_TOKEN_FILE_NAME`]),
/// its keyring-unavailable marker (`cache/`), its settings and its
/// conversations. Without it the directory is `antigravity-cli`
/// ([`AGY_STATE_SUBDIR`]).
///
/// Observed with agy 1.2.3, 1.3.5, 1.4.5 and 1.4.7 (Linux, temporary `HOME`,
/// file accesses traced; `specs/3rd-Party-Agents/AntiGravity.md` § Where the
/// app data directory is): the value is joined to `$HOME/.gemini` and
/// cleaned lexically (`a/../b` is `b`, `..` leaves `.gemini`, an empty value
/// is `.gemini` itself), `~` is not expanded, an absolute value makes agy
/// refuse to start (`must not be absolute`), `GEMINI_DIR` does not move it,
/// and the last occurrence wins.
pub const AGY_APP_DATA_DIR_OPTION: &str = "app_data_dir";

/// The `agy` options that take a value (agy 1.2.3 to 1.4.7 `--help`). Go's
/// `flag` package gives such an option the next argument when its value is
/// not attached with `=`, so `--add-dir --app_data_dir=x` names no app data
/// directory.
const AGY_VALUE_OPTIONS: &[&str] = &[
    "add-dir",
    "agent",
    "conversation",
    "effort",
    "i",
    "input-format",
    "json-schema",
    "log-file",
    "mode",
    "model",
    "output-format",
    "p",
    "print",
    "print-timeout",
    "project",
    "prompt",
    "prompt-interactive",
];

/// Every `--app_data_dir` value in an `agy` argument vector, in order (agy
/// uses the last), in each form Go's `flag` package accepts:
/// `--app_data_dir=X`, `-app_data_dir=X`, `--app_data_dir X` and
/// `-app_data_dir X`. An empty value is kept (`--app_data_dir=`).
///
/// The value of another option that takes one is skipped, and `--` ends the
/// options, as for agy. Arguments that are not options are passed over
/// rather than ending the scan (agy refuses to start with one), so the scan
/// never misses an occurrence agy would read.
pub fn app_data_dir_values<S: AsRef<std::ffi::OsStr>>(args: &[S]) -> Vec<String> {
    let mut values = Vec::new();
    let mut args = args.iter().map(|arg| arg.as_ref().to_string_lossy());
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let Some(option) = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-')) else {
            continue;
        };
        let (name, attached) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        if name == AGY_APP_DATA_DIR_OPTION {
            match attached {
                Some(value) => values.push(value.to_string()),
                None => values.extend(args.next().map(|value| value.into_owned())),
            }
        } else if attached.is_none() && AGY_VALUE_OPTIONS.contains(&name) {
            args.next();
        }
    }
    values
}

/// Where an `--app_data_dir` value puts agy's app data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyAppDataDir {
    /// A directory inside `HOME`, relative to it and cleaned lexically as
    /// agy cleans it (`.gemini/<value>`; `.gemini` itself for an empty
    /// value, `HOME` itself for `..`).
    UnderHome(PathBuf),
    /// An absolute value: agy refuses to start with it.
    Absolute,
    /// A value whose `..` components lead out of `HOME`.
    OutsideHome,
}

/// The app data directory an `--app_data_dir` `value` names
/// ([`AGY_APP_DATA_DIR_OPTION`]): `.gemini/<value>` relative to `HOME`,
/// cleaned lexically.
pub fn app_data_dir_under_home(value: &str) -> AgyAppDataDir {
    use std::path::Component;
    let mut dir = PathBuf::from(".gemini");
    for component in Path::new(value).components() {
        match component {
            Component::Normal(name) => dir.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !dir.pop() {
                    return AgyAppDataDir::OutsideHome;
                }
            }
            Component::RootDir | Component::Prefix(_) => return AgyAppDataDir::Absolute,
        }
    }
    AgyAppDataDir::UnderHome(dir)
}

/// Credential paths relative to `AgentLaunchConfig::home_dir`.
///
/// The two token files are `agy`'s file fallbacks (see
/// [`AgyCredentialLocations`]). Each holds a JSON object of the form
/// `{"auth_method":"consumer","token":{"access_token":"...",...}}` (the other
/// observed method is `gcp`). A login that lives only in the OS keyring has no
/// path here. `config/config.json` carries the user settings that keep a
/// projected home from re-running onboarding.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from(AGY_STATE_SUBDIR).join(AGY_CLI_TOKEN_FILE_NAME),
        PathBuf::from(AGY_JETSKI_TOKEN_RELATIVE_PATH),
        PathBuf::from(".gemini/config/config.json"),
    ]
}

/// The file whose freshness tells `agy` that the OS keyring cannot be used.
///
/// When `agy` (1.3.5, and 1.4.x as far as is known) fails to reach the
/// keyring it touches this file and, for the next hour, skips the keyring and
/// keeps its login in the token files only. Only the file's mtime matters.
pub const AGY_KEYRING_UNAVAILABLE_MARKER_NAME: &str = "antigravity-keyring-unavailable";

/// How long `agy` honours a [`AGY_KEYRING_UNAVAILABLE_MARKER_NAME`] marker
/// after its mtime. Older markers are ignored and the keyring is tried again.
pub const AGY_KEYRING_UNAVAILABLE_MARKER_TTL: std::time::Duration =
    std::time::Duration::from_secs(60 * 60);

/// The two keyring-unavailable markers `agy` consults for a launch whose
/// `HOME` is `home` and whose `GEMINI_DIR` is `<home>/.gemini` (the value
/// [`AntiGravityAgent::prepare_launch`] sets).
///
/// Each of `agy`'s two credential stacks has its own marker:
///
/// - the CLI stack: `<GEMINI_DIR>/antigravity-cli/cache/<marker>`;
/// - the login / language-server stack: `$HOME/.gemini/cache/<marker>`
///   (that stack ignores `GEMINI_DIR`).
pub fn keyring_unavailable_marker_paths(home: &Path) -> [PathBuf; 2] {
    [
        home.join(AGY_STATE_SUBDIR)
            .join("cache")
            .join(AGY_KEYRING_UNAVAILABLE_MARKER_NAME),
        home.join(".gemini").join("cache").join(AGY_KEYRING_UNAVAILABLE_MARKER_NAME),
    ]
}

/// The markers [`mark_os_keyring_unavailable`] keeps fresh in a home a
/// stored login is projected into: the two of
/// [`keyring_unavailable_marker_paths`], then the `cache` marker of each of
/// the [`AGY_ALTERNATE_DATA_ROOTS`], which the login is written to too (the
/// CLI stack's marker moves with its app data directory, decision Q58). The
/// caller makes those data roots real directories of the home first.
pub fn projected_keyring_unavailable_marker_paths(home: &Path) -> Vec<PathBuf> {
    let mut markers = keyring_unavailable_marker_paths(home).to_vec();
    markers.extend(AGY_ALTERNATE_DATA_ROOTS.iter().map(|root| {
        home.join(".gemini")
            .join(root)
            .join("cache")
            .join(AGY_KEYRING_UNAVAILABLE_MARKER_NAME)
    }));
    markers
}

/// Make an `agy` launched with `HOME=home` keep its login in the token files
/// under `home` and never read or write the OS keyring.
///
/// The keyring is per login session, not per `HOME`: an `agy` whose `HOME`
/// is an Agent Harbor managed home still reaches the host user's keyring
/// entry, reads the host login *ahead of* any projected token file, and saves
/// a refreshed token back into the host entry. For a launch that projects a
/// stored account that defeats account isolation twice over: the session
/// runs as the host login, and a refresh overwrites the host login with the
/// projected account's token.
///
/// `agy` has no setting or variable that disables the keyring. It does skip
/// the keyring while a [`keyring_unavailable_marker_paths`] marker is fresh,
/// so both markers are created or have their mtime set to now. Call this
/// immediately before every launch: a marker expires after
/// [`AGY_KEYRING_UNAVAILABLE_MARKER_TTL`], so a session that outlives it may
/// resume using the keyring (for its next save, and for any read).
///
/// The environment-based fallbacks `agy` also has (SSH, container, WSL, no
/// D-Bus session bus) are deliberately not used. Clearing
/// `DBUS_SESSION_BUS_ADDRESS` alone is insufficient, because `agy` also
/// treats an existing `/run/user/<uid>/bus` as a usable session bus, and it
/// would break D-Bus users among the commands the agent runs (a libsecret
/// git credential helper, desktop notifications, `xdg-open` portals).
///
/// The markers are made outside the agent's sandbox, in a home the agent
/// can write (a managed home `$AH_HOME/agents/<agent>`, or a host-home
/// projection, whose marker directories are real directories of its own),
/// so each goes through [`crate::managed_home_files::touch`]: a symbolic
/// link planted anywhere below `home`, at a marker too, is refused (an
/// error) rather than followed, and nothing behind it is created or has its
/// modification time set.
pub async fn mark_os_keyring_unavailable(home: &Path) -> std::io::Result<()> {
    // Below an empty base the markers' paths are relative to the home.
    for marker in projected_keyring_unavailable_marker_paths(Path::new("")) {
        crate::managed_home_files::touch(home, &marker).map_err(std::io::Error::other)?;
    }
    Ok(())
}

/// Whether `value` is a `StoredToken` `agy` can authenticate with: auth
/// method `consumer` or `gcp` and a non-empty `token.access_token`.
pub fn is_usable_stored_token(value: &serde_json::Value) -> bool {
    AntiGravityAgent::oauth_access_token(value).is_some()
}

/// Where an `agy` login was found, or was looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyCredentialLocation {
    /// The OS keyring entry [`AGY_KEYRING_ENTRY`].
    Keyring,
    /// The CLI stack's `antigravity-oauth-token` file.
    CliTokenFile(PathBuf),
    /// The login stack's `jetski-standalone-oauth-token` file.
    JetskiTokenFile(PathBuf),
}

impl fmt::Display for AgyCredentialLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keyring => write!(f, "OS keyring ({AGY_KEYRING_ENTRY})"),
            Self::CliTokenFile(path) | Self::JetskiTokenFile(path) => {
                write!(f, "{}", path.display())
            }
        }
    }
}

/// The two token files an `agy` login may be stored in, as absolute paths.
///
/// `None` means the home directory the path hangs off could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCredentialLocations {
    /// `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
    pub cli_token_file: Option<PathBuf>,
    /// `~/.gemini/jetski-standalone-oauth-token`.
    pub jetski_token_file: Option<PathBuf>,
}

impl AgyCredentialLocations {
    /// The host's locations. `GEMINI_DIR` relocates the CLI file only, and
    /// otherwise the real user home is used. `GEMINI_DIR` is the only
    /// relocation knob `agy` reads: there is no `ANTIGRAVITY_HOME` (a
    /// `strings` sweep of the binary finds no such name). The login stack
    /// ignores it.
    pub fn from_process_env() -> Self {
        let real_home = ah_core::resolve_real_user_home();
        let cli_state_dir = std::env::var("GEMINI_DIR")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|gemini_dir| PathBuf::from(gemini_dir).join("antigravity-cli"))
            .or_else(|| real_home.as_ref().map(|home| home.join(AGY_STATE_SUBDIR)));
        Self {
            cli_token_file: cli_state_dir.map(|dir| dir.join(AGY_CLI_TOKEN_FILE_NAME)),
            jetski_token_file: real_home.map(|home| home.join(AGY_JETSKI_TOKEN_RELATIVE_PATH)),
        }
    }

    /// The locations inside an explicit home directory, such as the temporary
    /// `HOME` of a credential acquisition run.
    pub fn under_home(home: &Path) -> Self {
        Self {
            cli_token_file: Some(home.join(AGY_STATE_SUBDIR).join(AGY_CLI_TOKEN_FILE_NAME)),
            jetski_token_file: Some(home.join(AGY_JETSKI_TOKEN_RELATIVE_PATH)),
        }
    }

    /// The same locations with the CLI stack's file in the app data
    /// directory a launch selects ([`selected_data_root`]), under the home
    /// the default CLI file hangs off. A directory agy cannot use (absolute,
    /// or outside HOME) leaves no CLI file to find.
    pub fn with_data_root(mut self, data_root: &AgyAppDataDir) -> Self {
        let default = Path::new(".gemini").join(AGY_DEFAULT_DATA_ROOT);
        if matches!(data_root, AgyAppDataDir::UnderHome(dir) if *dir == default) {
            return self;
        }
        let home = self
            .cli_token_file
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        self.cli_token_file = match data_root {
            AgyAppDataDir::UnderHome(dir) => {
                home.map(|home| home.join(dir).join(AGY_CLI_TOKEN_FILE_NAME))
            }
            AgyAppDataDir::Absolute | AgyAppDataDir::OutsideHome => None,
        };
        self
    }
}

/// A usable `agy` login and where it came from.
#[derive(Clone)]
pub struct ResolvedAgyCredential {
    /// Where the login was read from.
    pub location: AgyCredentialLocation,
    /// The validated `StoredToken` JSON.
    pub credential: serde_json::Value,
}

impl fmt::Debug for ResolvedAgyCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAgyCredential")
            .field("location", &self.location)
            .field("credential", &"<redacted>")
            .finish()
    }
}

/// No location held a usable `agy` login.
///
/// Holds one secret-free line per location, in the order checked. Each line
/// says why that location was not used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCredentialsNotFound {
    /// `(location, reason)` pairs in resolution order.
    pub checked: Vec<(String, String)>,
}

impl fmt::Display for AgyCredentialsNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no usable AntiGravity (agy) login was found; checked, in order:"
        )?;
        for (location, reason) in &self.checked {
            write!(f, "\n  - {location}: {reason}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AgyCredentialsNotFound {}

/// What [`AgyCredentialResolver::login_presence`] could tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyLoginPresence {
    /// A login is there (the keyring entry, unread, or a valid token file).
    Present(AgyCredentialLocation),
    /// Definitively no login: every location was asked and answered.
    Absent(AgyCredentialsNotFound),
    /// No valid token file, and the keyring could not be asked; the reason.
    Unknown(String),
}

/// The refusal of a one-shot `agy` launch with no login
/// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast").
pub fn one_shot_no_login_refusal(not_found: &AgyCredentialsNotFound) -> String {
    let checked = not_found
        .checked
        .iter()
        .map(|(location, reason)| format!("{location}: {reason}"))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "agy: no login found (checked {checked}); run `agy` once on this host and complete its \
         browser sign-in"
    )
}

/// The refusal of a one-shot `agy` launch that runs a projected stored
/// account but whose `--app_data_dir` selects `data_root`, a data root the
/// projection does not write the login to ([`data_root_is_projected`]): `agy`
/// would ask for a browser sign-in there.
pub fn one_shot_unprojected_data_root_refusal(value: &str) -> String {
    format!(
        "agy: --app_data_dir={value} makes agy read its login from that data root, where Agent \
         Harbor does not place the stored agy account this launch uses (it places it in the data \
         roots {} under the Gemini home); drop --app_data_dir or name one of those",
        projected_data_roots().collect::<Vec<_>>().join(", ")
    )
}

impl From<AgyCredentialsNotFound> for AgentError {
    fn from(error: AgyCredentialsNotFound) -> Self {
        AgentError::CredentialCopyFailed(error.to_string())
    }
}

/// Finds `agy`'s login the way `agy` itself does.
///
/// # Resolution order
///
/// 1. The OS keyring entry [`AGY_KEYRING_ENTRY`]. `agy` reads it first and
///    writes its login there whenever the keyring works.
/// 2. `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
///    This is the CLI stack's fallback, and the only location older `agy`
///    releases used.
/// 3. `~/.gemini/jetski-standalone-oauth-token`. This is the login stack's
///    fallback, and that stack ignores `GEMINI_DIR`.
///
/// Every candidate goes through the same validator. A candidate that is
/// missing, unreadable, invalid, or (for the keyring) unavailable is recorded
/// and the next one is tried. A keyring failure therefore never hides a usable
/// file. When nothing is usable, [`AgyCredentialsNotFound`] lists every
/// location with its reason, and never includes token content.
pub struct AgyCredentialResolver<'a> {
    keyring: Option<&'a dyn KeyringReader>,
    locations: AgyCredentialLocations,
}

impl<'a> AgyCredentialResolver<'a> {
    /// A resolver over `locations`. With `keyring: None` the keyring step is
    /// skipped entirely. That is right for an explicit temporary home, which
    /// the global keyring does not belong to.
    pub fn new(keyring: Option<&'a dyn KeyringReader>, locations: AgyCredentialLocations) -> Self {
        Self { keyring, locations }
    }

    /// The host resolver: the real OS keyring (see [`SystemKeyring`] for the
    /// `AH_DISABLE_KEYCHAIN_FALLBACK` switch) and the host's token files.
    pub fn system() -> AgyCredentialResolver<'static> {
        AgyCredentialResolver::new(
            Some(&SystemKeyring),
            AgyCredentialLocations::from_process_env(),
        )
    }

    /// Read and validate the first usable login, in resolution order.
    pub async fn resolve(&self) -> Result<ResolvedAgyCredential, AgyCredentialsNotFound> {
        let mut checked = Vec::new();
        if let Some(keyring) = self.keyring {
            match keyring.read_secret(&AGY_KEYRING_ENTRY).await {
                KeyringLookup::Found(secret) => {
                    match decode_go_keyring_value(secret.expose())
                        .and_then(|value| validate_stored_token(&value))
                    {
                        Ok(credential) => {
                            return Ok(ResolvedAgyCredential {
                                location: AgyCredentialLocation::Keyring,
                                credential,
                            });
                        }
                        Err(reason) => checked.push((
                            AgyCredentialLocation::Keyring.to_string(),
                            format!("invalid: {reason}"),
                        )),
                    }
                }
                lookup => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    keyring_miss_reason(lookup),
                )),
            }
        }
        for (location, missing_label) in self.file_candidates() {
            let Some(location) = location else {
                checked.push((
                    missing_label.to_string(),
                    "home directory unknown".to_string(),
                ));
                continue;
            };
            let path = match &location {
                AgyCredentialLocation::CliTokenFile(path)
                | AgyCredentialLocation::JetskiTokenFile(path) => path,
                AgyCredentialLocation::Keyring => continue,
            };
            match read_token_file(path).await {
                Ok(credential) => {
                    return Ok(ResolvedAgyCredential {
                        location,
                        credential,
                    });
                }
                Err(reason) => checked.push((location.to_string(), reason)),
            }
        }
        Err(AgyCredentialsNotFound { checked })
    }

    /// Where a login is, without reading the keyring secret.
    ///
    /// Diagnostics use this. A keyring entry counts as present without being
    /// read or validated, because reading it may show a macOS access dialog.
    /// Files are read and validated as [`Self::resolve`] does.
    pub async fn locate(&self) -> Result<AgyCredentialLocation, AgyCredentialsNotFound> {
        let mut checked = Vec::new();
        if let Some(keyring) = self.keyring {
            match keyring.contains(&AGY_KEYRING_ENTRY).await {
                KeyringLookup::Found(()) => return Ok(AgyCredentialLocation::Keyring),
                KeyringLookup::NotFound => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    "not found".to_string(),
                )),
                KeyringLookup::Unavailable(reason) => checked.push((
                    AgyCredentialLocation::Keyring.to_string(),
                    format!("keyring unavailable: {reason}"),
                )),
            }
        }
        // Reuse `resolve` for the files: skipping the keyring step leaves
        // exactly the file candidates in order.
        let files_only = AgyCredentialResolver::new(None, self.locations.clone());
        match files_only.resolve().await {
            Ok(resolved) => Ok(resolved.location),
            Err(mut files) => {
                checked.append(&mut files.checked);
                Err(AgyCredentialsNotFound { checked })
            }
        }
    }

    /// Whether `agy` has a login, as far as can be known without reading the
    /// keyring secret.
    ///
    /// [`AgyLoginPresence::Absent`] only when the answer is definitive: the
    /// keyring answered that it has no entry (or there is no session bus, so
    /// `agy` cannot reach a keyring either, or this resolver has no keyring),
    /// and neither token file holds a valid login. A keyring that is locked,
    /// slow, disabled for Agent Harbor or otherwise unavailable may still
    /// hold the login, so the answer is then [`AgyLoginPresence::Unknown`].
    /// A one-shot launch is refused only on `Absent`
    /// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast").
    pub async fn login_presence(&self) -> AgyLoginPresence {
        let mut keyring_unknown: Option<crate::os_keyring::KeyringUnavailable> = None;
        if let Some(keyring) = self.keyring {
            match keyring.contains(&AGY_KEYRING_ENTRY).await {
                KeyringLookup::Found(()) => {
                    return AgyLoginPresence::Present(AgyCredentialLocation::Keyring);
                }
                KeyringLookup::NotFound => {}
                KeyringLookup::Unavailable(unavailable)
                    if unavailable.kind == KeyringUnavailableKind::NoSessionBus => {}
                KeyringLookup::Unavailable(unavailable) => keyring_unknown = Some(unavailable),
            }
        }
        match self.locate_files().await {
            Ok(location) => AgyLoginPresence::Present(location),
            Err(not_found) => match keyring_unknown {
                Some(unavailable) => AgyLoginPresence::Unknown(format!(
                    "{}: keyring unavailable: {unavailable}",
                    AgyCredentialLocation::Keyring
                )),
                None => AgyLoginPresence::Absent(self.locate().await.err().unwrap_or(not_found)),
            },
        }
    }

    /// The first valid token file, without consulting the keyring.
    async fn locate_files(&self) -> Result<AgyCredentialLocation, AgyCredentialsNotFound> {
        AgyCredentialResolver::new(None, self.locations.clone())
            .resolve()
            .await
            .map(|resolved| resolved.location)
    }

    /// The file candidates in resolution order, each with the label used when
    /// its home directory is unknown.
    fn file_candidates(&self) -> [(Option<AgyCredentialLocation>, &'static str); 2] {
        [
            (
                self.locations.cli_token_file.clone().map(AgyCredentialLocation::CliTokenFile),
                "<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token",
            ),
            (
                self.locations
                    .jetski_token_file
                    .clone()
                    .map(AgyCredentialLocation::JetskiTokenFile),
                "~/.gemini/jetski-standalone-oauth-token",
            ),
        ]
    }
}

/// The user-facing reason a keyring lookup that found nothing usable gives.
fn keyring_miss_reason<T>(lookup: KeyringLookup<T>) -> String {
    match lookup {
        KeyringLookup::Found(_) => "found".to_string(),
        KeyringLookup::NotFound => "not found".to_string(),
        KeyringLookup::Unavailable(reason) => format!("keyring unavailable: {reason}"),
    }
}

/// Validate `agy`'s `StoredToken` JSON, from the keyring or a token file.
///
/// The value must carry a recognized `auth_method` and an OAuth `token` object
/// with a non-empty `access_token`. Fields `agy` adds beyond those
/// (`refresh_token`, `expiry`, `id_token`, ...) are kept as they are. A value
/// that parses as JSON but carries no usable access token is rejected here,
/// rather than being stored as a credential that silently fails at launch.
///
/// The error is secret-free. A parse error from `serde_json` names a position,
/// never input text, because parsing into a `Value` cannot fail with a type
/// mismatch that would quote it.
fn validate_stored_token(content: &str) -> Result<serde_json::Value, String> {
    let value: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("not valid JSON ({e})"))?;
    if AntiGravityAgent::oauth_access_token(&value).is_none() {
        return Err(
            "it must use auth_method `consumer` or `gcp` and contain a non-empty \
                    `token.access_token`; run `agy` once and sign in to populate it"
                .to_string(),
        );
    }
    Ok(value)
}

/// Read and validate one token file. The error is the per-location reason:
/// `not found`, `unreadable: …` or `invalid: …`.
async fn read_token_file(path: &Path) -> Result<serde_json::Value, String> {
    let content = match tokio::fs::read_to_string(path).await {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("not found".to_string());
        }
        Err(error) => return Err(format!("unreadable: {error}")),
    };
    validate_stored_token(&content).map_err(|reason| format!("invalid: {reason}"))
}

/// The prefix Google issues installed-app OAuth client secrets with, built
/// from parts so the literal never appears in this repository (committing a
/// secret, or a secret-shaped string, is forbidden). The secret itself is
/// never hard-coded: it is scanned out of the installed agy binary at
/// custody time (`specs/Remote-LLM-Proxy-Google-Logins.md` § Google OAuth logins (agy),
/// decision Q32), because agy's login files do not carry it.
const AGY_OAUTH_SECRET_PREFIX: &str = concat!("GOCS", "PX-");

/// The length of the part of an installed-app client secret after
/// [`AGY_OAUTH_SECRET_PREFIX`]: Google issues them as the prefix and 28
/// characters of `[A-Za-z0-9_-]` (35 in all), the shape every secret in agy
/// 1.4.5 has.
const AGY_OAUTH_SECRET_BODY_LEN: usize = 28;

/// Every distinct Google OAuth client secret embedded in `binary` (an agy
/// executable), in the order found. agy embeds more than one, and nothing in
/// the file reliably pairs a secret with a client id, so the proxy records
/// all candidates and tries each at refresh (`ah_credentials::google_login`).
///
/// Each secret is cut at its fixed length rather than matched to the end of
/// the run of secret characters: agy is a Go program, and Go lays its string
/// literals out back to back with no separator, so a secret is directly
/// followed by the next literal (observed in agy 1.4.5: one secret followed
/// by a lowercase word, two secrets adjacent to each other). A greedy match
/// would record strings Google rejects as `invalid_client`.
pub fn extract_google_oauth_secrets(binary: &[u8]) -> Vec<String> {
    let prefix = AGY_OAUTH_SECRET_PREFIX.as_bytes();
    let is_secret_byte = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    while let Some(offset) = binary[at..].windows(prefix.len()).position(|window| window == prefix)
    {
        let start = at + offset;
        let body_start = start + prefix.len();
        at = body_start;
        let Some(body) = binary.get(body_start..body_start + AGY_OAUTH_SECRET_BODY_LEN) else {
            continue;
        };
        // A body holding the prefix is a shorter string followed by another
        // secret, not a secret.
        if !body.iter().all(is_secret_byte) || body.windows(prefix.len()).any(|w| w == prefix) {
            continue;
        }
        // The body bytes are ASCII, so the conversion cannot fail.
        if let Ok(secret) = std::str::from_utf8(&binary[start..body_start + body.len()]) {
            if !out.iter().any(|existing| existing == secret) {
                out.push(secret.to_string());
            }
        }
    }
    out
}

/// Resolve the agy binary for OAuth-client extraction: `AH_AGY_BINARY`, else
/// `AH_ANTIGRAVITY_BINARY`, else `agy` on `PATH`.
fn agy_binary_for_oauth() -> Option<PathBuf> {
    for var in ["AH_AGY_BINARY", "AH_ANTIGRAVITY_BINARY"] {
        if let Some(value) = std::env::var_os(var) {
            let value = value.to_string_lossy();
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    which::which("agy").ok()
}

/// The agy Google OAuth client (its secret candidates) read from the
/// installed agy binary, with the public consumer client id
/// ([`ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID`]). `None` when no
/// agy binary is found or it embeds no such secret. Recorded alongside
/// an agy login when it is taken into custody on a proxy store, so the
/// remote proxy can refresh the Google access token without a hard-coded
/// secret (decision Q32).
pub fn agy_google_oauth_client() -> Option<ah_credentials::google_login::GoogleOauthClient> {
    agy_google_oauth_client_from_binary(&agy_binary_for_oauth()?)
}

/// [`agy_google_oauth_client`] for an explicit binary path (tests, and the
/// real-binary extraction under test).
pub fn agy_google_oauth_client_from_binary(
    path: &Path,
) -> Option<ah_credentials::google_login::GoogleOauthClient> {
    let bytes = std::fs::read(path).ok()?;
    let secrets = extract_google_oauth_secrets(&bytes);
    ah_credentials::google_login::GoogleOauthClient::new(
        None,
        ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
        &serde_json::Value::from(secrets),
    )
}

/// Replace the file at `path` with `bytes` by renaming a new temporary file
/// next to it over it. A link at `path` is replaced, not followed, so the
/// file it names is never written.
async fn replace_session_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let written = async {
        let mut file = options.open(&temporary).await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, bytes).await?;
        file.sync_all().await
    }
    .await;
    let replaced = match written {
        Ok(()) => tokio::fs::rename(&temporary, path).await,
        Err(error) => Err(error),
    };
    if replaced.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    replaced
}

/// Unified executor for AntiGravity CLI (agy).
pub struct AntiGravityAgent {
    binary_path: String,
}

impl AntiGravityAgent {
    pub fn new() -> Self {
        // `AH_ANTIGRAVITY_BINARY` as written, else `agy` on `PATH`, else the
        // bare name (`binary_resolver::launch_resolution`).
        let binary_path = crate::binary_resolver::resolve_agent_binary(
            ah_domain_types::AgentSoftware::AntiGravity,
        )
        .path;
        Self { binary_path }
    }

    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        let version_regex = Regex::new(r"(\d+\.\d+\.\d+)").map_err(|e| {
            AgentError::VersionDetectionFailed(format!("Regex compilation failed: {e}"))
        })?;

        if let Some(caps) = version_regex.captures(output) {
            Ok(AgentVersion {
                version: caps[1].to_string(),
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {output}"
            )))
        }
    }

    /// The `HOME` agy runs with: a `HOME` the launch environment sets (a
    /// stored account projected for a host-home launch runs agy in a home of
    /// its own that mirrors the caller's), else the launch's home directory.
    fn launch_home(config: &AgentLaunchConfig) -> PathBuf {
        config
            .env_vars
            .iter()
            .rev()
            .find(|(key, value)| key == "HOME" && !value.is_empty())
            .map(|(_, home)| PathBuf::from(home))
            .unwrap_or_else(|| config.home_dir.clone())
    }

    fn antigravity_home(config: &AgentLaunchConfig) -> PathBuf {
        Self::launch_home(config).join(AGY_STATE_SUBDIR)
    }

    fn session_log_file(config: &AgentLaunchConfig) -> PathBuf {
        let session_id = config
            .env_vars
            .iter()
            .rev()
            .find(|(key, _)| key == "AH_SESSION_ID")
            .and_then(|(_, value)| uuid::Uuid::parse_str(value.trim()).ok())
            .filter(|id| id.get_version() == Some(uuid::Version::Random));
        let file_name = session_id
            .map(|id| format!("agy-{id}.log"))
            .unwrap_or_else(|| "agy.log".to_owned());
        Self::antigravity_home(config).join(file_name)
    }

    fn oauth_access_token(value: &serde_json::Value) -> Option<&str> {
        let auth_method = value.get("auth_method")?.as_str()?;
        if !matches!(auth_method, "consumer" | "gcp") {
            return None;
        }

        value
            .get("token")?
            .get("access_token")?
            .as_str()
            .filter(|token| !token.trim().is_empty())
    }

    /// Seed agy's onboarding state (`cache/onboarding.json`) and the
    /// launch's non-interactive settings (`settings.json`) into the default
    /// app data directory of the session home, best effort: a failure is
    /// logged and the launch goes on. Each file is replaced atomically
    /// ([`replace_session_file`]), never written through a link, and nothing
    /// is written below a directory on the way that is a link: either would
    /// write a file of whatever the link names (the caller's own agy
    /// settings) instead of the session's.
    async fn seed_session_settings(config: &AgentLaunchConfig) {
        let home = Self::launch_home(config);
        let gemini_cli_dir = Self::antigravity_home(config);
        let gemini_cache_dir = gemini_cli_dir.join("cache");
        for dir in [&home.join(".gemini"), &gemini_cli_dir, &gemini_cache_dir] {
            if tokio::fs::symlink_metadata(dir).await.is_ok_and(|m| m.file_type().is_symlink()) {
                debug!("Not seeding agy settings through the link {dir:?}");
                return;
            }
        }
        if let Err(e) = tokio::fs::create_dir_all(&gemini_cache_dir).await {
            debug!("Failed to create gemini cache dir: {e}");
        } else {
            let onboarding_json = r#"{
  "consumerOnboardingComplete": true,
  "enterpriseOnboardingComplete": false,
  "onboardingComplete": true
}"#;
            if let Err(e) = replace_session_file(
                &gemini_cache_dir.join("onboarding.json"),
                onboarding_json.as_bytes(),
            )
            .await
            {
                debug!("Failed to write onboarding.json: {e}");
            }
        }

        // Persist the non-interactive policy in the task-scoped home so a
        // headless tool call cannot remain waiting for an approval prompt
        // that has no reader. Agent Harbor owns the process sandbox for the
        // complete agent tree, so AntiGravity's additional terminal policy
        // stays disabled rather than creating a second, conflicting policy
        // boundary around commands.
        let settings_path = gemini_cli_dir.join("settings.json");
        let mut settings = serde_json::json!({
            "enableTelemetry": false,
            "enableTerminalSandbox": false,
            "toolPermission": "always-proceed",
            "trustedWorkspaces": [config.working_dir.to_string_lossy()],
        });
        // A model is written only when one was requested or the file already
        // names one; otherwise AntiGravity keeps its own default
        // (specs/Model-Selection.md).
        let model = config.model.clone().or_else(|| {
            std::fs::read(&settings_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|settings| settings["model"].as_str().map(str::to_owned))
        });
        if let Some(model) = model {
            settings["model"] = serde_json::Value::String(model);
        }
        if let Err(e) = replace_session_file(
            &settings_path,
            &serde_json::to_vec_pretty(&settings)
                .expect("serializing a static AntiGravity settings object cannot fail"),
        )
        .await
        {
            debug!("Failed to write settings.json: {e}");
        }
    }

    async fn prepare_session_home(&self, config: &AgentLaunchConfig) -> AgentResult<()> {
        let agy_home = Self::antigravity_home(config);
        tokio::fs::create_dir_all(&agy_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create AntiGravity home {:?}: {e}",
                agy_home
            ))
        })?;

        // The onboarding state and the non-interactive settings below are
        // seeded only into a home Agent Harbor owns. A host-home launch
        // (`--home-isolation host`) runs agy in the caller's own home, or in
        // a projection home whose entries are links into it
        // (`ah-cli` `start_host_home_projection`), so the files there are the
        // caller's own agy settings: they are left as they are, and the
        // command line alone carries the launch's permission posture
        // (`--dangerously-skip-permissions`, `--sandbox=false`, `--add-dir`).
        if config.uses_isolated_home() {
            Self::seed_session_settings(config).await;
        } else {
            debug!(
                "Leaving agy's settings in the caller's own home {:?} unchanged",
                config.home_dir
            );
        }

        if config.copy_credentials {
            if let Some(system_home) = ah_core::resolve_real_user_home() {
                if system_home != config.home_dir {
                    if let Err(e) = crate::credentials::copy_files(
                        &self.credential_paths(),
                        &system_home,
                        &config.home_dir,
                    )
                    .await
                    {
                        debug!("Failed to copy AntiGravity credentials/config: {e}");
                    }
                }
            }
        }

        Ok(())
    }
}

impl Default for AntiGravityAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentExecutor for AntiGravityAgent {
    fn name(&self) -> &'static str {
        "agy"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = Command::new(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let version_output = if !stdout.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Self::parse_version(&version_output)
    }

    async fn prepare_launch(&self, config: AgentLaunchConfig) -> AgentResult<Command> {
        info!(
            "Preparing AntiGravity launch with prompt: {:?}",
            config.prompt.as_ref().map(|p| p.chars().take(50).collect::<String>())
        );

        self.prepare_session_home(&config).await?;

        let non_interactive = config.output_config.non_interactive || !config.interactive;

        // `agy` has no ACP mode. Its subcommand set is
        // {agent, agents, changelog, help, install, models, plugin, plugins,
        // update} — `agy acp` silently falls through to the interactive TUI,
        // which then blocks trying to open a TTY. Refuse explicitly rather than
        // hanging a caller that assumed ACP support.
        if config.acp_stdio_command.is_some() || config.acp_binary.is_some() {
            return Err(AgentError::ConfigurationError(
                "AntiGravity CLI (agy) does not implement ACP; launch it in headless \
                 (--print) or native TUI mode instead"
                    .to_string(),
            ));
        }

        let mut cmd = Command::new(&self.binary_path);
        // AH confines the process tree itself, so it always asks agy to skip
        // its own permission prompts (specs/CLI/direct-launchers.md
        // §"Permission posture"). An operator who already passed the same
        // flag after `--` gets it once: the passthrough copy is appended later.
        if !crate::passthrough_args::contains_option(
            &config.passthrough_args,
            &crate::passthrough_args::DANGEROUSLY_SKIP_PERMISSIONS,
        ) {
            cmd.arg("--dangerously-skip-permissions");
        }
        // AH already confines this entire process tree according to the selected
        // sandbox profile. Disable AntiGravity's optional terminal containment
        // so there is one policy owner. Its internal command transport may still
        // use an exebox helper even when this vendor policy is disabled.
        // `agent-config.agent-sandbox` decides it instead when set: its
        // `--sandbox=<bool>` arrives among the agent-config arguments
        // (`crate::agent_config::agent_sandbox`).
        if !config.agent_config_args.iter().any(|arg| arg.starts_with("--sandbox=")) {
            cmd.arg("--sandbox=false");
        }

        // The CLI otherwise prints only a generic termination message for
        // bootstrap and tool failures. Keep its detailed native log in the
        // task-scoped managed home so operators can diagnose a failed session
        // without exposing or mutating the user's global AntiGravity state.
        // Recorded launches use a session-specific name, preventing concurrent
        // workspaces in one projected home from interleaving ownership records.
        cmd.arg("--log-file").arg(Self::session_log_file(&config));

        cmd.env("HOME", &config.home_dir);
        cmd.env("USERPROFILE", &config.home_dir);
        // agy 1.2.3 to 1.4.7 read none of their state through GEMINI_DIR: it
        // lives in `$HOME/.gemini/<--app_data_dir>` (traced;
        // [`AGY_APP_DATA_DIR_OPTION`]), and there is no ANTIGRAVITY_HOME /
        // AGY_* env surface. GEMINI_DIR is still set, to the same
        // `$HOME/.gemini`, for Agent Harbor's own session discovery, which
        // reads it (`agy_session::source::gemini_dir_for_current_user`).
        cmd.env("GEMINI_DIR", config.home_dir.join(".gemini"));
        cmd.env("AH_AGENT_WORKING_DIR", &config.working_dir);
        // The OS cwd AND `$PWD`: `agy` is an Electron/Node application. The
        // `--new-project` binding below is what actually selects the project, so
        // this is defence in depth rather than a live defect — but leaving the
        // two disagreeing is exactly the shape that bit OpenCode. See
        // `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);
        // `agy` does not infer an active project or workspace from the process
        // cwd. `--new-project` binds this isolated session to a fresh project and
        // `--add-dir` registers its only workspace root. Without both, command
        // tools reject every Cwd and leave headless tool calls waiting forever.
        cmd.arg("--new-project").arg("--add-dir").arg(&config.working_dir);

        // Model selection is a flag, not an env var.
        if let Some(model) = config.model.as_deref().filter(|m| !m.trim().is_empty()) {
            cmd.arg("--model").arg(model);
        }

        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // The operator's arguments after `--`, verbatim. The prompt below
        // travels as an option value, so their relative order is immaterial.
        // Shared Agent Configuration's launch arguments (`crate::agent_config`:
        // session settings such as the reasoning effort), before the operator's own.
        cmd.args(&config.agent_config_args);
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        if non_interactive {
            let prompt = config.prompt.clone().unwrap_or_default();
            if !prompt.trim().is_empty() {
                cmd.arg("--print").arg(prompt);
            }
            cmd.stdin(Stdio::null());
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
        } else {
            // `--prompt-interactive` seeds the TUI with an opening prompt and
            // then hands the session to the user, which is what a native-TUI
            // launch wants; a bare positional prompt is not accepted.
            if let Some(prompt) = &config.prompt {
                if !prompt.trim().is_empty() {
                    cmd.arg("--prompt-interactive").arg(prompt);
                }
            }
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit());
            cmd.stderr(Stdio::inherit());
        }

        // Agent Notification Channel M6: the turn-boundary hooks TUI injection
        // relies on, when `ah agent start` armed it for this session.
        config
            .apply_turn_hooks(
                crate::notification_capability::TurnHookFormat::AntiGravity,
                &mut cmd,
            )
            .await?;
        Ok(cmd)
    }

    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;
        Ok(child)
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    /// `agy` authenticates through a stored OAuth token, not an API key.
    ///
    /// The binary exposes no `AGY_API_KEY` (the only `AGY_*` name it contains
    /// is `AGY_BUSINESS_PAYGO_TIER`), so the stored login, resolved by
    /// [`AgyCredentialResolver::system`], is the single source.
    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        match AgyCredentialResolver::system().resolve().await {
            Ok(resolved) => Ok(Self::oauth_access_token(&resolved.credential).map(str::to_string)),
            Err(error) => {
                debug!("No AntiGravity login available: {error}");
                Ok(None)
            }
        }
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let data_dir = self.state_dir(home_dir);
        let archive_path = home_dir.join("antigravity-session.tar.gz");
        export_directory(&data_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        import_directory(session_archive, &self.state_dir(home_dir)).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();
        for line in output.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }
        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".gemini").join("config")
    }

    /// Everything `agy` persists lives under `~/.gemini/antigravity-cli`:
    /// the OAuth token, `conversations/*.db`, `brain/<id>/…/transcript.jsonl`,
    /// and `history.jsonl`. Exporting the whole subtree keeps a session
    /// self-contained.
    fn state_dir(&self, home: &Path) -> PathBuf {
        home.join(AGY_STATE_SUBDIR)
    }
}

#[async_trait::async_trait]
impl CredentialAcquirer for AntiGravityAgent {
    fn agent_kind(&self) -> &'static str {
        "agy"
    }

    async fn launch_for_login(&self, _home_dir: &Path) -> AgentResult<Child> {
        Err(AgentError::ConfigurationError(
            "AntiGravity interactive login not supported".to_string(),
        ))
    }

    /// The login under an explicit `home_dir`: its two token files only. The
    /// OS keyring belongs to the host session, not to that home.
    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        let resolver =
            AgyCredentialResolver::new(None, AgyCredentialLocations::under_home(home_dir));
        Ok(resolver.resolve().await?.credential)
    }

    /// The host login, in [`AgyCredentialResolver`]'s resolution order:
    /// keyring, then the CLI token file, then the login-stack token file.
    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        let resolved = AgyCredentialResolver::system().resolve().await?;
        debug!(location = %resolved.location, "Read the AntiGravity login");
        Ok(resolved.credential)
    }
}

impl AntiGravityAgent {
    /// Where the host's `agy` login is, without reading a keyring secret (see
    /// [`AgyCredentialResolver::locate`]). `ah health` reports this.
    pub async fn locate_system_credentials() -> Result<AgyCredentialLocation, AgyCredentialsNotFound>
    {
        AgyCredentialResolver::system().locate().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `--app_data_dir` values agy reads, in every Go `flag` form and in
    /// order; values of other options and arguments after `--` are not
    /// occurrences (observed with agy 1.2.3 to 1.4.7: `--add-dir
    /// --app_data_dir=x` and `-- --app_data_dir=x` leave the default
    /// directory, the last of two occurrences wins).
    #[test]
    #[serial_test::parallel(env)]
    fn app_data_dir_values_follow_agy_option_parsing() {
        let cases: &[(&[&str], &[&str])] = &[
            (&["--app_data_dir=a"], &["a"]),
            (&["-app_data_dir=a"], &["a"]),
            (&["--app_data_dir", "a"], &["a"]),
            (&["-app_data_dir", "a", "--sandbox=false"], &["a"]),
            (&["--print", "hi", "--app_data_dir=a"], &["a"]),
            (&["--app_data_dir=a", "--app_data_dir", "b"], &["a", "b"]),
            (&["--app_data_dir="], &[""]),
            (&["--app_data_dir=~/x"], &["~/x"]),
            // Another option's value, the end of the options, look-alikes.
            (&["--add-dir", "--app_data_dir=a"], &[]),
            (&["-p", "--app_data_dir=a"], &[]),
            (&["--model", "-app_data_dir", "a"], &[]),
            (&["--", "--app_data_dir=a"], &[]),
            (&["--app_data_dir_other=a", "--app_data_dirx", "b"], &[]),
            // An attached value does not consume the next argument.
            (&["--print=hi", "--app_data_dir=a"], &["a"]),
            // A trailing option without its value names nothing.
            (&["--app_data_dir"], &[]),
            // A positional argument (agy refuses it) does not end the scan.
            (&["hello", "--app_data_dir=a"], &["a"]),
        ];
        for (args, expected) in cases {
            let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
            assert_eq!(
                app_data_dir_values(&args),
                expected.iter().map(|value| value.to_string()).collect::<Vec<_>>(),
                "{args:?}"
            );
        }
    }

    /// The app data directory of each `--app_data_dir` value, as agy 1.2.3 to
    /// 1.4.7 resolved it (traced): joined to `$HOME/.gemini` and cleaned
    /// lexically, `~` literal, absolute values refused.
    #[test]
    #[serial_test::parallel(env)]
    fn app_data_dir_resolves_under_the_home_as_agy_resolves_it() {
        let under = |dir: &str| AgyAppDataDir::UnderHome(PathBuf::from(dir));
        for (value, expected) in [
            ("antigravity", under(".gemini/antigravity")),
            ("foo/", under(".gemini/foo")),
            ("./rel", under(".gemini/rel")),
            ("sub/dir", under(".gemini/sub/dir")),
            ("a/../b", under(".gemini/b")),
            ("~/tilde", under(".gemini/~/tilde")),
            ("", under(".gemini")),
            (".", under(".gemini")),
            ("../up", under("up")),
            ("..", under("")),
            ("../../out", AgyAppDataDir::OutsideHome),
            ("a/../../../x", AgyAppDataDir::OutsideHome),
            ("/srv/agy", AgyAppDataDir::Absolute),
        ] {
            assert_eq!(app_data_dir_under_home(value), expected, "{value:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_agent_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");
    }

    /// M5: the executor's identity and its state layout must agree with the
    /// agent registry, or `agent_by_name` resolves an executor that writes
    /// somewhere the watcher never looks.
    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_executor_name() {
        let agent = AntiGravityAgent::new();
        assert_eq!(agent.name(), "agy");

        let home = PathBuf::from("/tmp/agy-home");
        assert_eq!(
            agent.state_dir(&home),
            home.join(".gemini").join("antigravity-cli"),
            "state must live under agy's real home, not ~/.antigravity"
        );
    }

    /// `agy` shares Gemini's home; it never creates `~/.antigravity`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_config_dir() {
        let agent = AntiGravityAgent::new();
        let home = PathBuf::from("/tmp/session-home");
        assert_eq!(
            agent.config_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/config")
        );
        assert_eq!(
            agent.state_dir(&home),
            PathBuf::from("/tmp/session-home/.gemini/antigravity-cli")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_antigravity_parse_version() {
        let version = AntiGravityAgent::parse_version("agy 1.2.3").unwrap();
        assert_eq!(version.version, "1.2.3");
    }

    /// Verifies credential discovery targets the OAuth token agy actually
    /// writes, not the `auth.json` an earlier revision assumed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agy_credential_paths() {
        let paths = credential_paths();
        assert_eq!(paths.len(), 3);
        assert_eq!(
            paths[0],
            PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token")
        );
        assert_eq!(
            paths[1],
            PathBuf::from(".gemini/jetski-standalone-oauth-token")
        );
        assert_eq!(paths[2], PathBuf::from(".gemini/config/config.json"));
    }

    /// Both stacks' keyring-unavailable markers are created under the given
    /// home (never the real one), and a stale marker is made fresh again, so
    /// every launch restarts `agy`'s one-hour file-only window.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_keyring_markers_are_created_and_refreshed() {
        let fx = ResolverFixture::new("keyring-markers");
        let home = fx._dir.path();
        let markers = projected_keyring_unavailable_marker_paths(home);
        assert_eq!(
            markers,
            [
                home.join(".gemini/antigravity-cli/cache/antigravity-keyring-unavailable"),
                home.join(".gemini/cache/antigravity-keyring-unavailable"),
                home.join(".gemini/antigravity/cache/antigravity-keyring-unavailable"),
                home.join(".gemini/antigravity-ide/cache/antigravity-keyring-unavailable"),
            ]
        );

        mark_os_keyring_unavailable(home).await.expect("create markers");
        let fresh = |path: &Path| {
            let modified = std::fs::metadata(path).expect("marker").modified().expect("mtime");
            std::time::SystemTime::now().duration_since(modified).unwrap_or_default()
                < std::time::Duration::from_secs(60)
        };
        for marker in &markers {
            assert!(
                fresh(marker),
                "{} must be fresh; {}",
                marker.display(),
                fx.context()
            );
        }

        // Age both markers past agy's one-hour window, then mark again.
        let stale = std::time::SystemTime::now() - 2 * AGY_KEYRING_UNAVAILABLE_MARKER_TTL;
        for marker in &markers {
            std::fs::File::options()
                .write(true)
                .open(marker)
                .and_then(|file| file.set_modified(stale))
                .expect("age marker");
            assert!(!fresh(marker), "{}", fx.context());
        }
        mark_os_keyring_unavailable(home).await.expect("refresh markers");
        for marker in &markers {
            assert!(
                fresh(marker),
                "{} must be refreshed; {}",
                marker.display(),
                fx.context()
            );
        }
    }

    /// A link planted in a managed home — at a directory on the way to a
    /// keyring marker, or at a marker itself — is refused, not followed. The
    /// launcher makes the markers outside the agent's sandbox, so a followed
    /// link would create, or set the modification time of, whatever the link
    /// names: an empty file or directory anywhere the operator can write, or
    /// the operator's own agy marker, which keeps their own `agy` off the OS
    /// keyring for an hour.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_keyring_markers_never_follow_a_link_planted_in_a_managed_home() {
        // Every path below `dir`, relative to it, without following links.
        fn tree(dir: &Path) -> Vec<PathBuf> {
            let mut found = Vec::new();
            let mut pending = vec![dir.to_path_buf()];
            while let Some(next) = pending.pop() {
                for entry in std::fs::read_dir(&next).unwrap() {
                    let path = entry.unwrap().path();
                    if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                        pending.push(path.clone());
                    }
                    found.push(path.strip_prefix(dir).unwrap().to_path_buf());
                }
            }
            found.sort();
            found
        }
        let marker = |dir: &str| Path::new(dir).join(AGY_KEYRING_UNAVAILABLE_MARKER_NAME);
        let stale = std::time::SystemTime::now() - 2 * AGY_KEYRING_UNAVAILABLE_MARKER_TTL;
        // Where the link is planted, and what it names in `outside`: the
        // directory itself, a file that does not exist, or an existing file.
        for (link, names) in [
            (PathBuf::from(".gemini"), None),
            (PathBuf::from(".gemini/cache"), None),
            (marker(".gemini/antigravity-cli/cache"), Some("absent")),
            (marker(".gemini/cache"), Some("existing")),
        ] {
            let home = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let existing = outside.path().join("existing");
            std::fs::write(&existing, "the operator's own\n").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&existing)
                .and_then(|file| file.set_modified(stale))
                .unwrap();
            let mtime = || std::fs::metadata(&existing).unwrap().modified().unwrap();
            let before = mtime();
            let planted = home.path().join(&link);
            std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
            let target = names.map_or(outside.path().to_path_buf(), |name| {
                outside.path().join(name)
            });
            std::os::unix::fs::symlink(&target, &planted).unwrap();

            let result = mark_os_keyring_unavailable(home.path()).await;

            assert_eq!(
                tree(outside.path()),
                [PathBuf::from("existing")],
                "{}: nothing is created behind the link",
                link.display()
            );
            assert_eq!(
                std::fs::read_to_string(&existing).unwrap(),
                "the operator's own\n"
            );
            assert_eq!(
                mtime(),
                before,
                "{}: the file behind the link is not touched",
                link.display()
            );
            let error = result.expect_err("a planted link is refused").to_string();
            assert!(
                error.contains("is a symbolic link"),
                "{}: {error}",
                link.display()
            );
        }
    }

    /// A token file must match the structured credential schema written by agy;
    /// accepting the older invented string shape would provision a credential
    /// that the real binary rejects at launch time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agy_validates_structured_oauth_token() {
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).unwrap();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let log_path = log_dir.join(format!(
            "oauth-token-validation-{}-{nonce}.log",
            std::process::id()
        ));
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("antigravity-oauth-token");
        let invalid_cases = [
            (
                "missing-auth-method",
                r#"{"token":{"access_token":"token"}}"#,
            ),
            (
                "unknown-auth-method",
                r#"{"auth_method":"oauth","token":{"access_token":"token"}}"#,
            ),
            ("missing-token", r#"{"auth_method":"consumer"}"#),
            (
                "string-token",
                r#"{"auth_method":"consumer","token":"token"}"#,
            ),
            (
                "missing-access-token",
                r#"{"auth_method":"consumer","token":{"refresh_token":"refresh"}}"#,
            ),
            (
                "empty-access-token",
                r#"{"auth_method":"consumer","token":{"access_token":"  \t"}}"#,
            ),
        ];
        let mut diagnostics = String::new();
        let mut outcomes = Vec::new();

        for (name, content) in invalid_cases {
            tokio::fs::write(&path, content).await.unwrap();
            let result = read_token_file(&path).await;
            diagnostics.push_str(&format!("case={name} result={result:?}\n"));
            outcomes.push((name, result));
        }

        tokio::fs::write(
            &path,
            r#"{"auth_method":"consumer","token":{"access_token":" valid-token ","token_type":"Bearer","refresh_token":"refresh","expiry":"2099-01-01T00:00:00Z"}}"#,
        )
        .await
        .unwrap();
        let valid = read_token_file(&path).await;
        diagnostics.push_str(&format!("case=valid result={valid:?}\n"));
        std::fs::write(&log_path, diagnostics).unwrap();

        for (name, outcome) in outcomes {
            let err = outcome.expect_err("invalid token must be rejected");
            assert!(
                err.to_string().contains("non-empty `token.access_token`"),
                "unexpected error for {name}: {err}; log={} size={} bytes",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
        assert!(
            valid.is_ok(),
            "agy's structured token must be accepted; log={} size={} bytes",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert_eq!(
            valid.as_ref().ok().and_then(AntiGravityAgent::oauth_access_token),
            Some(" valid-token "),
            "validated credential must expose its OAuth access token"
        );

        let gcp = serde_json::json!({
            "auth_method": "gcp",
            "token": { "access_token": "gcp-token" }
        });
        assert_eq!(
            AntiGravityAgent::oauth_access_token(&gcp),
            Some("gcp-token")
        );
    }

    // ---------------------------------------------------------------------
    // Credential resolution: keyring -> CLI token file -> jetski token file.
    //
    // These use `FakeKeyring` (justified in `os_keyring::test_support`): the
    // host keyring is global to the login session and must never be read by
    // a test. Token files live in a temp directory passed explicitly through
    // `AgyCredentialLocations`, so neither HOME nor GEMINI_DIR is consulted.
    // ---------------------------------------------------------------------

    use crate::os_keyring::test_support::FakeKeyring;

    /// A fixture `StoredToken` whose access token is `access`. Every value is
    /// an obviously fake fixture string.
    fn stored_token(access: &str) -> String {
        serde_json::json!({
            "token": {
                "access_token": access,
                "token_type": "Bearer",
                "refresh_token": "fixture-refresh-token",
                "expiry": "2099-01-01T00:00:00Z"
            },
            "auth_method": "consumer",
            "id_token": "fixture-id-token",
            "fixture_extra_field": {"tolerated": true}
        })
        .to_string()
    }

    struct ResolverFixture {
        _dir: tempfile::TempDir,
        locations: AgyCredentialLocations,
        log_path: PathBuf,
    }

    impl ResolverFixture {
        fn new(test: &str) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let locations = AgyCredentialLocations::under_home(dir.path());
            let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-agents/antigravity");
            std::fs::create_dir_all(&log_dir).expect("create log dir");
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let log_path = log_dir.join(format!("{test}-{}-{nonce}.log", std::process::id()));
            std::fs::write(&log_path, format!("{test}\n")).expect("write log");
            Self {
                _dir: dir,
                locations,
                log_path,
            }
        }

        fn write_cli(&self, content: &str) {
            write_file(
                self.locations.cli_token_file.as_ref().expect("cli path"),
                content,
            );
        }

        fn write_jetski(&self, content: &str) {
            write_file(
                self.locations.jetski_token_file.as_ref().expect("jetski path"),
                content,
            );
        }

        /// Resolve with `keyring`, logging only the outcome's location or
        /// error (both secret-free by construction).
        async fn resolve(
            &self,
            keyring: &FakeKeyring,
        ) -> Result<ResolvedAgyCredential, AgyCredentialsNotFound> {
            let result = AgyCredentialResolver::new(Some(keyring), self.locations.clone())
                .resolve()
                .await;
            let line = match &result {
                Ok(resolved) => format!("resolved from {}\n", resolved.location),
                Err(error) => format!("{error}\n"),
            };
            let mut log = std::fs::read_to_string(&self.log_path).unwrap_or_default();
            log.push_str(&line);
            std::fs::write(&self.log_path, log).expect("append log");
            result
        }

        fn context(&self) -> String {
            format!(
                "log={} size={} bytes",
                self.log_path.display(),
                std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
            )
        }
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write token file");
    }

    fn access_token(resolved: &ResolvedAgyCredential) -> &str {
        AntiGravityAgent::oauth_access_token(&resolved.credential).expect("access token")
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_reads_keyring_only_login() {
        let fx = ResolverFixture::new("resolver-keyring-only");
        let resolved = fx
            .resolve(&FakeKeyring::holding(&stored_token(
                "fixture-keyring-access",
            )))
            .await
            .unwrap_or_else(|e| panic!("keyring login must resolve: {e}; {}", fx.context()));
        assert_eq!(resolved.location, AgyCredentialLocation::Keyring);
        assert_eq!(access_token(&resolved), "fixture-keyring-access");
        assert_eq!(
            resolved.credential["fixture_extra_field"]["tolerated"], true,
            "extra StoredToken fields are kept"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_reads_legacy_cli_file_only_login() {
        let fx = ResolverFixture::new("resolver-cli-file-only");
        fx.write_cli(&stored_token("fixture-cli-access"));
        let resolved = fx
            .resolve(&FakeKeyring::empty())
            .await
            .unwrap_or_else(|e| panic!("CLI file must resolve: {e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::CliTokenFile(fx.locations.cli_token_file.clone().unwrap())
        );
        assert_eq!(access_token(&resolved), "fixture-cli-access");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_reads_jetski_file_only_login() {
        let fx = ResolverFixture::new("resolver-jetski-only");
        fx.write_jetski(&stored_token("fixture-jetski-access"));
        let resolved = fx
            .resolve(&FakeKeyring::unavailable("fixture: no session bus"))
            .await
            .unwrap_or_else(|e| panic!("jetski file must resolve: {e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::JetskiTokenFile(fx.locations.jetski_token_file.clone().unwrap())
        );
        assert_eq!(access_token(&resolved), "fixture-jetski-access");
    }

    /// agy reads the keyring first, so a stale fallback file must not win
    /// over the live keyring login, and the CLI file precedes the jetski file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_prefers_keyring_then_cli_file() {
        let fx = ResolverFixture::new("resolver-precedence");
        fx.write_cli(&stored_token("fixture-cli-access"));
        fx.write_jetski(&stored_token("fixture-jetski-access"));

        let resolved = fx
            .resolve(&FakeKeyring::holding(&stored_token(
                "fixture-keyring-access",
            )))
            .await
            .unwrap_or_else(|e| panic!("{e}; {}", fx.context()));
        assert_eq!(
            resolved.location,
            AgyCredentialLocation::Keyring,
            "{}",
            fx.context()
        );
        assert_eq!(access_token(&resolved), "fixture-keyring-access");

        let resolved = fx
            .resolve(&FakeKeyring::empty())
            .await
            .unwrap_or_else(|e| panic!("{e}; {}", fx.context()));
        assert_eq!(
            access_token(&resolved),
            "fixture-cli-access",
            "{}",
            fx.context()
        );
    }

    /// With nothing usable, the error names all three locations, in order,
    /// each with its reason, and carries no token content.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_error_lists_every_location() {
        let fx = ResolverFixture::new("resolver-nothing");
        // The CLI file exists but holds no access token; its refresh token is
        // a recognisable fixture that must not leak into the message.
        fx.write_cli(
            r#"{"auth_method":"consumer","token":{"refresh_token":"fixture-leak-canary"}}"#,
        );
        let error = fx
            .resolve(&FakeKeyring::unavailable("fixture: no session bus"))
            .await
            .expect_err("nothing usable must be an error");
        let message = error.to_string();
        let cli = fx.locations.cli_token_file.clone().unwrap();
        let jetski = fx.locations.jetski_token_file.clone().unwrap();
        assert_eq!(
            error.checked,
            vec![
                (
                    "OS keyring (service \"gemini\", account \"antigravity\")".to_string(),
                    "keyring unavailable: fixture: no session bus".to_string()
                ),
                (
                    cli.display().to_string(),
                    "invalid: it must use auth_method `consumer` or `gcp` and contain a \
                     non-empty `token.access_token`; run `agy` once and sign in to populate it"
                        .to_string()
                ),
                (jetski.display().to_string(), "not found".to_string()),
            ],
            "{}",
            fx.context()
        );
        assert!(!message.contains("fixture-leak-canary"), "{message}");

        let error = fx.resolve(&FakeKeyring::empty()).await.expect_err("still nothing usable");
        assert_eq!(error.checked[0].1, "not found", "{}", fx.context());
    }

    /// go-keyring stores a macOS Keychain value base64-encoded (or, in older
    /// releases, hex-encoded) behind a prefix. The resolver must decode both.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_decodes_go_keyring_prefixes() {
        use base64::Engine as _;
        let fx = ResolverFixture::new("resolver-go-keyring-prefixes");
        let token = stored_token("fixture-encoded-access");
        for value in [
            format!(
                "{}{}",
                crate::os_keyring::GO_KEYRING_BASE64_PREFIX,
                base64::engine::general_purpose::STANDARD.encode(&token)
            ),
            format!(
                "{}{}",
                crate::os_keyring::GO_KEYRING_HEX_PREFIX,
                hex::encode(&token)
            ),
        ] {
            let resolved = fx.resolve(&FakeKeyring::holding(&value)).await.unwrap_or_else(|e| {
                panic!("encoded keyring value must decode: {e}; {}", fx.context())
            });
            assert_eq!(access_token(&resolved), "fixture-encoded-access");
        }
    }

    /// An unusable keyring value must not stop the import while a valid file
    /// exists, and when no file exists the keyring's reason is reported.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_invalid_keyring_value_falls_through() {
        let fx = ResolverFixture::new("resolver-invalid-keyring");
        let invalid =
            FakeKeyring::holding(r#"{"auth_method":"consumer","token":"fixture-leak-canary"}"#);

        let error = fx.resolve(&invalid).await.expect_err("no file yet");
        assert!(
            error.checked[0].1.starts_with("invalid: "),
            "{:?}; {}",
            error.checked,
            fx.context()
        );
        assert!(!error.to_string().contains("fixture-leak-canary"));

        let not_json = FakeKeyring::holding("fixture-leak-canary not json");
        let error = fx.resolve(&not_json).await.expect_err("no file yet");
        assert!(
            error.checked[0].1.starts_with("invalid: not valid JSON"),
            "{:?}",
            error.checked
        );
        assert!(!error.to_string().contains("fixture-leak-canary"));

        fx.write_jetski(&stored_token("fixture-jetski-access"));
        let resolved = fx
            .resolve(&invalid)
            .await
            .unwrap_or_else(|e| panic!("file must be used: {e}; {}", fx.context()));
        assert_eq!(access_token(&resolved), "fixture-jetski-access");
    }

    /// HL11: a one-shot launch is refused only when agy definitively has no
    /// login. The keyring answering "no entry" (or there being no session bus
    /// at all) with both token files missing or invalid is `Absent`; an entry
    /// is `Present` unread (a keyring-only login is never refused); a locked
    /// or otherwise unavailable keyring is `Unknown`, because it may hold the
    /// login; a valid file is `Present` whatever the keyring says.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_login_presence_is_absent_only_when_definitive() {
        use crate::os_keyring::KeyringUnavailableKind;
        let fx = ResolverFixture::new("login-presence");
        let presence = |keyring: Option<&'static FakeKeyring>| {
            let locations = fx.locations.clone();
            async move {
                AgyCredentialResolver::new(keyring.map(|k| k as &dyn KeyringReader), locations)
                    .login_presence()
                    .await
            }
        };
        let leak = |keyring: FakeKeyring| -> &'static FakeKeyring { Box::leak(Box::new(keyring)) };
        let empty = leak(FakeKeyring::empty());
        let entry = leak(FakeKeyring::holding("fixture-unread-value"));
        let locked = leak(FakeKeyring::unavailable_as(
            KeyringUnavailableKind::Locked,
            "fixture: locked collection",
        ));
        let timeout = leak(FakeKeyring::unavailable_as(
            KeyringUnavailableKind::Timeout,
            "fixture: no answer",
        ));
        let no_bus = leak(FakeKeyring::unavailable_as(
            KeyringUnavailableKind::NoSessionBus,
            "fixture: no session bus",
        ));
        let disabled = leak(FakeKeyring::unavailable_as(
            KeyringUnavailableKind::Disabled,
            "fixture: disabled",
        ));

        match presence(Some(empty)).await {
            AgyLoginPresence::Absent(not_found) => {
                assert_eq!(not_found.checked.len(), 3, "{not_found}; {}", fx.context());
                let refusal = one_shot_no_login_refusal(&not_found);
                assert!(
                    refusal.starts_with("agy: no login found (checked OS keyring")
                        && refusal.ends_with(
                            "run `agy` once on this host and complete its browser sign-in"
                        ),
                    "{refusal}"
                );
            }
            other => panic!(
                "NotFound and no files is Absent, got {other:?}; {}",
                fx.context()
            ),
        }
        assert!(matches!(
            presence(Some(no_bus)).await,
            AgyLoginPresence::Absent(_)
        ));
        assert!(matches!(presence(None).await, AgyLoginPresence::Absent(_)));
        assert_eq!(
            presence(Some(entry)).await,
            AgyLoginPresence::Present(AgyCredentialLocation::Keyring),
            "a keyring-only login is never refused"
        );
        for unknown in [locked, timeout, disabled] {
            match presence(Some(unknown)).await {
                AgyLoginPresence::Unknown(reason) => {
                    assert!(reason.contains("keyring unavailable: fixture"), "{reason}")
                }
                other => panic!("an unavailable keyring is Unknown, got {other:?}"),
            }
        }

        // An invalid file is still no login; a valid one is a login.
        fx.write_cli(r#"{"access_token":"fixture-not-a-stored-token"}"#);
        assert!(matches!(
            presence(Some(empty)).await,
            AgyLoginPresence::Absent(_)
        ));
        fx.write_jetski(&stored_token("fixture-jetski-access"));
        for keyring in [Some(empty), Some(locked), Some(no_bus), None] {
            assert!(
                matches!(
                    presence(keyring).await,
                    AgyLoginPresence::Present(AgyCredentialLocation::JetskiTokenFile(_))
                ),
                "a valid token file is a login; {}",
                fx.context()
            );
        }
    }

    /// `locate` reports a keyring entry without reading it, and otherwise
    /// falls back to the validated files with the same reasons as `resolve`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_resolver_locate_does_not_need_the_secret() {
        let fx = ResolverFixture::new("resolver-locate");
        // An entry whose value would not validate still counts as present:
        // `locate` must not read (and so cannot validate) the secret.
        let keyring = FakeKeyring::holding("fixture-unread-value");
        let found = AgyCredentialResolver::new(Some(&keyring), fx.locations.clone())
            .locate()
            .await
            .expect("keyring entry present");
        assert_eq!(found, AgyCredentialLocation::Keyring);

        let empty = FakeKeyring::empty();
        let error = AgyCredentialResolver::new(Some(&empty), fx.locations.clone())
            .locate()
            .await
            .expect_err("nothing present");
        assert_eq!(error.checked.len(), 3, "{error}");

        fx.write_cli(&stored_token("fixture-cli-access"));
        let found = AgyCredentialResolver::new(Some(&empty), fx.locations.clone())
            .locate()
            .await
            .expect("CLI file present");
        assert!(matches!(found, AgyCredentialLocation::CliTokenFile(_)));
    }

    /// `extract_credentials` reads an explicit home and never the keyring.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn antigravity_extract_credentials_reads_both_files_under_home() {
        let home = tempfile::tempdir().expect("tempdir");
        let agent = AntiGravityAgent::new();
        let error = agent.extract_credentials(home.path()).await.expect_err("empty home");
        let message = error.to_string();
        assert!(!message.contains("OS keyring"), "{message}");
        assert!(
            message.contains("jetski-standalone-oauth-token: not found"),
            "{message}"
        );

        write_file(
            &home.path().join(AGY_JETSKI_TOKEN_RELATIVE_PATH),
            &stored_token("fixture-jetski-access"),
        );
        let credential = agent.extract_credentials(home.path()).await.expect("jetski file");
        assert_eq!(
            AntiGravityAgent::oauth_access_token(&credential),
            Some("fixture-jetski-access")
        );
    }

    /// agy has no ACP mode, so an ACP launch must fail fast instead of falling
    /// through to the interactive TUI and blocking on /dev/tty.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agy_rejects_acp_launch() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .prompt("hello")
            .acp_binary(PathBuf::from("agy"));

        let err = agent.prepare_launch(config).await.unwrap_err();
        assert!(
            err.to_string().contains("does not implement ACP"),
            "unexpected error: {err}"
        );
    }

    /// A host-home launch (`--home-isolation host`) runs agy in the caller's
    /// own home: its agy settings and onboarding state are the caller's, and
    /// the launch leaves them byte for byte as they were. (It used to replace
    /// `~/.gemini/antigravity-cli/settings.json` with the session's.) The
    /// caller's home here is a temporary stand-in (`HOME` and
    /// `_AH_TEST_HOME`), never the real one.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn agy_launch_in_the_callers_own_home_leaves_its_settings_unchanged() {
        let host_home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let _home = crate::test_support::EnvVarGuard::set_home(host_home.path());
        let agy_dir = host_home.path().join(AGY_STATE_SUBDIR);
        std::fs::create_dir_all(agy_dir.join("cache")).unwrap();
        let settings = "{\"model\":\"the-callers-model\",\"trustedWorkspaces\":[\"/src\"]}";
        let onboarding = "{\"onboardingComplete\":false,\"theirs\":1}";
        std::fs::write(agy_dir.join("settings.json"), settings).unwrap();
        std::fs::write(agy_dir.join("cache/onboarding.json"), onboarding).unwrap();
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(workspace.path())
            .prompt("hello");
        assert!(!config.uses_isolated_home());

        AntiGravityAgent::new().prepare_launch(config).await.expect("prepare_launch");

        assert_eq!(
            std::fs::read_to_string(agy_dir.join("settings.json")).unwrap(),
            settings
        );
        assert_eq!(
            std::fs::read_to_string(agy_dir.join("cache/onboarding.json")).unwrap(),
            onboarding
        );
    }

    /// In a home Agent Harbor owns, the session's settings and onboarding
    /// state replace links rather than writing through them, and nothing is
    /// seeded below a directory on the way that is a link: the files those
    /// links name (another home's agy settings) are never written.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn agy_session_settings_never_write_through_a_link() {
        let elsewhere = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let theirs = elsewhere.path().join("antigravity-cli");
        std::fs::create_dir_all(theirs.join("cache")).unwrap();
        let settings = "{\"model\":\"theirs\"}";
        let onboarding = "{\"theirs\":1}";
        std::fs::write(theirs.join("settings.json"), settings).unwrap();
        std::fs::write(theirs.join("cache/onboarding.json"), onboarding).unwrap();
        let unchanged = || {
            assert_eq!(
                std::fs::read_to_string(theirs.join("settings.json")).unwrap(),
                settings
            );
            assert_eq!(
                std::fs::read_to_string(theirs.join("cache/onboarding.json")).unwrap(),
                onboarding
            );
        };

        // The files are links: replaced by the session's own.
        let session = tempfile::tempdir().unwrap();
        let agy_dir = session.path().join(AGY_STATE_SUBDIR);
        std::fs::create_dir_all(agy_dir.join("cache")).unwrap();
        std::os::unix::fs::symlink(theirs.join("settings.json"), agy_dir.join("settings.json"))
            .unwrap();
        std::os::unix::fs::symlink(
            theirs.join("cache/onboarding.json"),
            agy_dir.join("cache/onboarding.json"),
        )
        .unwrap();
        let config = AgentLaunchConfig::new(session.path()).working_dir(workspace.path());
        AntiGravityAgent::new().prepare_launch(config).await.expect("prepare_launch");
        unchanged();
        for file in ["settings.json", "cache/onboarding.json"] {
            let metadata = std::fs::symlink_metadata(agy_dir.join(file)).unwrap();
            assert!(metadata.is_file(), "{file} is the session's own file");
        }
        let seeded: serde_json::Value =
            serde_json::from_slice(&std::fs::read(agy_dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(seeded["toolPermission"], "always-proceed");
        // The model of the settings the link named is still read.
        assert_eq!(seeded["model"], "theirs");

        // A directory on the way is a link: nothing is seeded through it.
        for linked in [".gemini", AGY_STATE_SUBDIR, ".gemini/antigravity-cli/cache"] {
            let session = tempfile::tempdir().unwrap();
            let link = session.path().join(linked);
            let target = match linked {
                ".gemini" => elsewhere.path().to_path_buf(),
                AGY_STATE_SUBDIR => theirs.clone(),
                _ => theirs.join("cache"),
            };
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let config = AgentLaunchConfig::new(session.path()).working_dir(workspace.path());
            AntiGravityAgent::new().prepare_launch(config).await.expect("prepare_launch");
            unchanged();
            let leftovers: Vec<_> = std::fs::read_dir(&theirs)
                .unwrap()
                .chain(std::fs::read_dir(theirs.join("cache")).unwrap())
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{linked}: {leftovers:?}");
        }
    }

    /// HL13: the data root an `agy` argument vector selects, in every form
    /// Go's `flag` accepts, and where its CLI token file is then read.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_data_root_follows_app_data_dir() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
        let under = |dir: &str| AgyAppDataDir::UnderHome(PathBuf::from(dir));
        for (argv, root) in [
            (args(&["-p", "hi"]), under(".gemini/antigravity-cli")),
            (
                args(&["--app_data_dir=antigravity", "-p", "hi"]),
                under(".gemini/antigravity"),
            ),
            (
                args(&["-app_data_dir", "antigravity-ide", "-p", "hi"]),
                under(".gemini/antigravity-ide"),
            ),
            (
                args(&["--app_data_dir=x", "--app_data_dir", "custom"]),
                under(".gemini/custom"),
            ),
            (args(&["--app_data_dir=/abs/root"]), AgyAppDataDir::Absolute),
        ] {
            assert_eq!(selected_data_root(&argv), root, "{argv:?}");
        }
        for (root, projected) in [
            (under(".gemini/antigravity-cli"), true),
            (under(".gemini/antigravity"), true),
            (under(".gemini/antigravity-ide"), true),
            (under(".gemini/custom"), false),
            (AgyAppDataDir::Absolute, false),
            (AgyAppDataDir::OutsideHome, false),
        ] {
            assert_eq!(data_root_is_projected(&root), projected, "{root:?}");
        }
        let home = Path::new("/h");
        let cli = |root: AgyAppDataDir| {
            AgyCredentialLocations::under_home(home).with_data_root(&root).cli_token_file
        };
        assert_eq!(
            cli(under(".gemini/antigravity-cli")),
            Some(home.join(".gemini/antigravity-cli/antigravity-oauth-token"))
        );
        assert_eq!(
            cli(under(".gemini/antigravity")),
            Some(home.join(".gemini/antigravity/antigravity-oauth-token"))
        );
        assert_eq!(cli(AgyAppDataDir::Absolute), None);
        assert_eq!(
            AgyCredentialLocations::under_home(home)
                .with_data_root(&under(".gemini/antigravity"))
                .jetski_token_file,
            Some(home.join(".gemini/jetski-standalone-oauth-token")),
            "the login stack's file does not move with the data root"
        );
        assert_eq!(
            projected_cli_token_relative_paths(),
            [
                PathBuf::from(".gemini/antigravity-cli/antigravity-oauth-token"),
                PathBuf::from(".gemini/antigravity/antigravity-oauth-token"),
                PathBuf::from(".gemini/antigravity-ide/antigravity-oauth-token"),
            ]
        );
    }

    /// Headless launches must use agy's real flag (`--print`), register the
    /// session workspace, point GEMINI_DIR at the projected home, and carry no
    /// invented AGY_* environment.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agy_prepare_launch_noninteractive() {
        let agent = AntiGravityAgent::new();
        let temp_dir = tempfile::tempdir().unwrap();
        let workspace_dir = tempfile::tempdir().unwrap();
        let config = AgentLaunchConfig::new(temp_dir.path())
            .working_dir(workspace_dir.path())
            .prompt("hello world")
            .model("gemini-3.6-flash-medium".to_string())
            .env("AH_SESSION_ID", "550e8400-e29b-41d4-a716-446655440000");

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let std_cmd = cmd.as_std();

        let settings_path = temp_dir.path().join(AGY_STATE_SUBDIR).join("settings.json");
        let settings: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&settings_path).expect("read task-scoped AntiGravity settings"),
        )
        .expect("parse task-scoped AntiGravity settings");

        let args: Vec<String> =
            std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let envs: std::collections::HashMap<String, Option<String>> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|s| s.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/antigravity");
        std::fs::create_dir_all(&log_dir).expect("create AntiGravity launch test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "headless-launch-{}-{unique}.log",
            std::process::id()
        ));
        std::fs::write(
            &log_path,
            format!("args={args:#?}\nenvs={envs:#?}\nsettings={settings:#?}\n"),
        )
        .expect("write AntiGravity launch test log");
        let log_context = format!("log={}", log_path.display());

        assert!(args.contains(&"--print".to_string()), "{log_context}");
        assert!(
            args.contains(&"--sandbox=false".to_string()),
            "AH must remain the sole process-sandbox owner; {log_context}"
        );
        assert!(args.contains(&"hello world".to_string()), "{log_context}");
        assert!(args.contains(&"--model".to_string()), "{log_context}");
        assert!(
            args.contains(&"gemini-3.6-flash-medium".to_string()),
            "{log_context}"
        );
        assert!(
            args.contains(&"--new-project".to_string()),
            "the isolated session must be bound to a project; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--add-dir" && Path::new(&pair[1]) == workspace_dir.path()
            }),
            "the session workspace must be registered explicitly; {log_context}"
        );
        assert!(
            args.windows(2).any(|pair| {
                pair[0] == "--log-file"
                    && Path::new(&pair[1])
                        == temp_dir
                            .path()
                            .join(AGY_STATE_SUBDIR)
                            .join("agy-550e8400-e29b-41d4-a716-446655440000.log")
            }),
            "native diagnostics must stay in the task-scoped home; {log_context}"
        );
        assert_eq!(
            envs.get("GEMINI_DIR").cloned().flatten(),
            Some(temp_dir.path().join(".gemini").to_string_lossy().into_owned()),
            "{log_context}"
        );
        assert_eq!(
            settings["toolPermission"], "always-proceed",
            "headless agy must not wait for an unreadable approval prompt; {log_context}"
        );
        assert_eq!(
            settings["enableTerminalSandbox"], false,
            "AH must disable AntiGravity's nested terminal sandbox; {log_context}"
        );
        assert_eq!(
            settings["trustedWorkspaces"],
            serde_json::json!([workspace_dir.path().to_string_lossy()]),
            "the trusted workspace must match the task workspace exactly; {log_context}"
        );
        for invented in ["AGY_API_KEY", "AGY_API_BASE_URL", "ANTIGRAVITY_HOME"] {
            assert!(
                !envs.contains_key(invented),
                "{invented} is not part of agy's environment surface; {log_context}"
            );
        }
    }
}

#[cfg(test)]
mod google_oauth_tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn extract_finds_distinct_installed_app_secrets_in_order() {
        // A synthetic buffer: the prefix is built from parts so no
        // secret-shaped literal appears in the source.
        let prefix = AGY_OAUTH_SECRET_PREFIX;
        let a = format!("{prefix}AAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let b = format!("{prefix}BBBBBBBBBBBBBBBBBBBBBBBBBBBB");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"\x00noise");
        buf.extend_from_slice(a.as_bytes());
        buf.extend_from_slice(b"\xff\x00mid");
        buf.extend_from_slice(b.as_bytes());
        buf.extend_from_slice(b"\x00");
        // A duplicate of `a` is not listed twice.
        buf.extend_from_slice(a.as_bytes());
        buf.extend_from_slice(b"\x00");
        // Too short to match.
        buf.extend_from_slice(format!("{prefix}short").as_bytes());
        let found = extract_google_oauth_secrets(&buf);
        assert_eq!(found, vec![a, b]);

        let client = ah_credentials::google_login::GoogleOauthClient::new(
            None,
            ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
            &serde_json::Value::from(found),
        )
        .expect("a client from the candidates");
        assert_eq!(
            client.client_id,
            ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID
        );
        assert_eq!(client.client_secret_candidates.len(), 2);

        assert!(extract_google_oauth_secrets(b"nothing here").is_empty());
        assert!(
            ah_credentials::google_login::GoogleOauthClient::new(
                None,
                ah_credentials::google_login::AGY_CONSUMER_CLIENT_ID,
                &serde_json::Value::from(Vec::<String>::new())
            )
            .is_none()
        );
    }

    /// Go lays string literals out back to back, so in agy 1.4.5 one secret
    /// is directly followed by a lowercase word and two secrets are adjacent.
    /// Each is cut at its fixed length, never extended into the neighbour.
    #[test]
    #[serial_test::parallel(env)]
    fn extract_cuts_secrets_out_of_adjacent_go_string_literals() {
        let prefix = AGY_OAUTH_SECRET_PREFIX;
        let a = format!("{prefix}a1Bc2de-fGh3IjKlM4nOpQrS5tU6");
        let b = format!("{prefix}V7wXyZ8-aBcDeFgH9iJkLmNoPq0r");
        let c = format!("{prefix}s1TuV2wXy_Z3aBcD4eFgH5iJkL6m");
        assert_eq!(a.len(), 35);
        let mut buf = Vec::new();
        buf.extend_from_slice(b"not connected");
        buf.extend_from_slice(a.as_bytes());
        buf.extend_from_slice(b"error%sOAuth: failed");
        buf.extend_from_slice(b.as_bytes());
        buf.extend_from_slice(c.as_bytes());
        buf.extend_from_slice(b" name in Mcp");
        // A secret-shaped string cut short by another prefix is not one.
        buf.extend_from_slice(format!("{prefix}short{prefix}").as_bytes());
        let found = extract_google_oauth_secrets(&buf);
        assert_eq!(found, vec![a, b, c]);
        assert!(found.iter().all(|secret| secret.len() == 35));
    }
}
