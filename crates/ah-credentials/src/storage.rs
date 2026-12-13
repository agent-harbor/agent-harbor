// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File layout and storage operations for credentials

use crate::{
    config::CredentialsConfig,
    crypto::{KdfParams, decrypt_credential_data, encrypt_credential_data},
    error::{Error, Result},
    types::Account,
    types::AccountRegistry,
    validation::{
        cleanup_stale_metadata, validate_account_name, validate_agent_type,
        validate_vault_object_agent_type,
    },
};
use fs2::FileExt as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::fs as async_fs;
use tokio::io::AsyncWriteExt;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const CREDENTIAL_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const CREDENTIAL_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Does `error` mean "another holder already has this advisory lock" rather than
/// a hard failure that must abort the transaction?
///
/// [`fs2::FileExt::try_lock_exclusive`] reports contention with the platform's
/// own error code, and only the unix code has a matching [`std::io::ErrorKind`]:
///
/// * unix — `flock(LOCK_EX | LOCK_NB)` fails with `EWOULDBLOCK`, which `std`
///   decodes to [`std::io::ErrorKind::WouldBlock`].
/// * Windows — `LockFileEx` with `LOCKFILE_FAIL_IMMEDIATELY` fails with
///   `ERROR_LOCK_VIOLATION` (33), which is absent from `std`'s Windows error
///   decoding and therefore arrives as the unstable `Uncategorized` kind.
///   `ERROR_SHARING_VIOLATION` (32) can surface for the same reason on
///   filesystems that report a conflicting open instead.
///
/// Matching only `WouldBlock` turns the first contended acquisition on Windows
/// into a hard error, so concurrent credential writers stop serializing and
/// fail instead of waiting — which for Claude OAuth means both preflights can
/// still race to exchange the same rotating refresh token. `fs2` exposes
/// [`fs2::lock_contended_error`] for exactly this comparison; it is the only
/// portable way to recognize the condition.
pub(crate) fn is_lock_contention(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    let contended = fs2::lock_contended_error();
    if error.raw_os_error().is_some() && error.raw_os_error() == contended.raw_os_error() {
        return true;
    }
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
            return true;
        }
    }
    false
}

/// Ensure the credentials directory structure exists with proper permissions
pub async fn ensure_credentials_dirs(config: &CredentialsConfig) -> Result<()> {
    let storage_dir = config.storage_dir()?;
    let keys_dir = config.keys_dir()?;
    let temp_dir = config.temp_dir()?;

    // Create directories with proper permissions (0700)
    create_dir_with_permissions(&storage_dir, 0o700).await?;
    create_dir_with_permissions(&keys_dir, 0o700).await?;
    create_dir_with_permissions(&temp_dir, 0o700).await?;

    Ok(())
}

/// Make `path` a directory this user owns with exactly `mode` (`0o700` at
/// every call site): create it, and any missing ancestor, when it is missing,
/// and secure it when it exists.
///
/// The credentials directory and every directory under it are owner-only
/// (`specs/CLI/credentials.md` § Storage: "owner-only permissions enforced
/// where supported"). The files in them are `0600`, but a directory anyone
/// may read still lists them, and the listing alone names every account and
/// agent (`keys/<account>/<agent>.json`; audit-mgr #638). So:
///
/// * **A missing directory** is created by `mkdir(2)` with `mode` itself
///   ([`fs::DirBuilder`] with [`DirBuilderExt::mode`]), never with the default
///   mode and a `chmod` afterwards: the umask can only narrow `mode`, so the
///   directory is never open to anyone else, not even for an instant.
///   Missing ancestors get the same mode. The creation is then verified: a
///   directory that came out with a permission bit beyond `mode` was open to
///   others from the start, so it is removed and refused, never tightened
///   into use. Owner bits the umask took away are restored.
/// * **An existing directory** this user owns is tightened to `mode`.
///   Directories elsewhere in this repository follow the same rule
///   (`specs/Sandboxing/Privileged-Daemon.md`: "tightens an existing one of
///   its own to `0700`").
/// * **An existing directory another user owns is refused**, untouched: this
///   user cannot make it private, and its owner could open it again at any
///   time. So is a symbolic link or anything that is not a directory.
///
/// The result is checked again after any change, so a directory that does not
/// end up as required is an error, never a silent success.
///
/// [`DirBuilderExt::mode`]: std::os::unix::fs::DirBuilderExt::mode
pub(crate) async fn create_dir_with_permissions(path: &Path, mode: u32) -> Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || create_dir_with_permissions_blocking(&path, mode))
        .await
        .map_err(|error| {
            Error::Io(std::io::Error::other(format!(
                "credential directory task failed: {error}"
            )))
        })?
}

/// [`create_dir_with_permissions`] for code already running on a blocking
/// thread.
pub(crate) fn create_dir_with_permissions_blocking(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid(2)` has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        secure_private_dir(path, mode, euid)
    }

    // Windows has no Unix modes to set; its ACLs are not managed here, and
    // `validate_permissions` says so.
    #[cfg(not(unix))]
    {
        let _ = mode;
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                Err(Error::PermissionDenied(path.to_path_buf()))
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(path)?;
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                        Err(Error::PermissionDenied(path.to_path_buf()))
                    }
                    Ok(_) => Ok(()),
                    Err(error) => Err(Error::Io(error)),
                }
            }
            Err(error) => Err(Error::Io(error)),
        }
    }
}

/// [`create_dir_with_permissions`] on unix, for a directory that must belong
/// to `owner` (the effective uid in production; a test names another uid to
/// stand for a directory someone else owns).
///
/// Every check reads the entry itself (`lstat(2)`), never what a symbolic link
/// at `path` points to. The `chmod(2)` in between can only narrow a mode, so a
/// directory swapped for a link between the check and the change can at worst
/// lose access for others to a file of this user's own, and the check after the
/// change then refuses it.
#[cfg(unix)]
fn secure_private_dir(path: &Path, mode: u32, owner: u32) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};

    let created = match fs::symlink_metadata(path) {
        Ok(_) => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                fs::DirBuilder::new().recursive(true).mode(mode).create(parent)?;
            }
            match fs::DirBuilder::new().mode(mode).create(path) {
                Ok(()) => true,
                // Another writer created it meanwhile: an existing directory.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(error) => return Err(Error::Io(error)),
            }
        }
        Err(error) => return Err(Error::Io(error)),
    };

    let checked = check_private_dir_entry(path, owner)?;
    let permissions = checked.mode() & 0o777;
    // Verify the creation: `mkdir(2)` applies `mode` narrowed by the umask, so
    // a directory this call made with a permission bit beyond `mode` did not
    // get it, and was open to others from its first instant (anyone could
    // have created entries in it). It is not tightened into use: it is
    // removed while still empty, and refused.
    if created && permissions & !mode != 0 {
        let _ = fs::remove_dir(path);
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "credential directory {} was created with mode {permissions:o} instead of \
                 {mode:o}; refusing to use it",
                path.display()
            ),
        )));
    }
    // An existing directory of this user's, or a new one whose owner bits
    // the umask narrowed (or that inherited a parent's set-group-ID bit):
    // set exactly `mode`.
    if checked.mode() & 0o7777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    let secured = check_private_dir_entry(path, owner)?;
    if secured.mode() & 0o7777 != mode {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "credential directory {} has mode {:o} after it was set to {mode:o}",
                path.display(),
                secured.mode() & 0o7777
            ),
        )));
    }
    Ok(())
}

/// `lstat(2)` of `path`, required to be a real directory (not a symbolic
/// link) that `owner` owns.
#[cfg(unix)]
fn check_private_dir_entry(path: &Path, owner: u32) -> Result<fs::Metadata> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    if metadata.uid() != owner {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to use credential directory {}: it belongs to uid {}, not to this \
                 user (uid {owner}), so it cannot be made owner-only (0700); change its owner \
                 or point `credentials.storage-path` at a directory of your own",
                path.display(),
                metadata.uid()
            ),
        )));
    }
    Ok(metadata)
}

/// Load the account registry from disk
pub async fn load_registry(config: &CredentialsConfig) -> Result<AccountRegistry> {
    let accounts_file = config.accounts_file()?;

    // "Is there a registry yet?" must be answered by `NotFound` specifically,
    // not by `Path::exists()`.
    //
    // `Path::exists()` is `metadata().is_ok()`, so it answers *false* for every
    // reason a stat can fail — permission denied, a reparse/symlink loop, a
    // failing disk — not only for genuine absence. Swallowing those into
    // `Ok(AccountRegistry::new())` publishes a phantom *empty* registry for a
    // store that is present but unreadable, and every caller then reasons from
    // an inventory it was never able to read. Concretely, it defeats the
    // explicit `--account` fail-closed guard in ah-cli's `resolve_account`
    // (commit `3d48bd312`): that guard only fires on `Err`, so an unreadable
    // registry instead reaches account lookup, misses, and tells the user
    // "Account 'x' not found. Run 'ah credentials list'" — pointing them at a
    // registry that is sitting right there and that they simply cannot read.
    //
    // `metadata` (which follows links) rather than `symlink_metadata`, so that
    // this probe answers the same question as the `read_to_string` below, which
    // also follows links. The cases differ:
    //
    // * A *dangling* symlink keeps today's answer of "absent" — the target
    //   really is gone, and the following read would fail with `NotFound`
    //   anyway. `symlink_metadata` would report `Ok` here and turn a missing
    //   registry into a hard error, a behaviour change beyond this fix.
    // * A symlink *loop*, or a link whose target cannot be read, is not
    //   absence; `metadata` reports it as the error it is and we propagate.
    //
    // Note this is deliberately not the same choice as the sibling
    // `create_dir_with_permissions`, which uses `symlink_metadata` and rejects
    // symlinks outright. That function is about to create and then trust a
    // directory, so it must refuse a substituted link. Refusing a symlinked
    // `accounts.toml` would instead be a new storage policy — it would break
    // anyone who keeps the registry in a dotfiles checkout — and is not what
    // this fix is for.
    match async_fs::metadata(&accounts_file).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AccountRegistry::new());
        }
        Err(error) => return Err(Error::Io(error)),
    }

    let content = async_fs::read_to_string(&accounts_file).await?;
    let mut registry: AccountRegistry = toml::from_str(&content)?;

    // Clean up stale metadata (e.g., long-lived error accounts) before semantic validation.
    // This allows us to drop obviously expired/error entries even if their timestamps are
    // inconsistent (which can otherwise cause validation to fail during load).
    let removed = cleanup_stale_metadata(&mut registry);

    // Validate against schema after cleanup so only relevant entries are checked.
    validate_registry_schema(&registry)?;
    if !removed.is_empty() {
        tracing::info!(
            "Removed {} stale account(s) from registry: {:?}",
            removed.len(),
            removed
        );
    }

    Ok(registry)
}

/// Check a registry parsed inside an [`edit_registry_document`] edit the way
/// [`load_registry`] checks what it returns: the schema and semantic checks,
/// applied after the stale-account cleanup. An edit that writes on behalf of
/// a registry [`load_registry`] would refuse calls this first, so it refuses
/// too rather than writing into a file no reader accepts. Accounts the
/// cleanup drops are the caller's to skip
/// ([`crate::validation::is_stale_account`]); this does not modify `registry`.
pub(crate) fn check_registry_as_loaded(registry: &AccountRegistry) -> Result<()> {
    let mut loaded = registry.clone();
    cleanup_stale_metadata(&mut loaded);
    validate_registry_schema(&loaded)
}

/// Validate registry against JSON schema (with caching for performance)
fn validate_registry_schema(registry: &AccountRegistry) -> Result<()> {
    use schemars::schema_for;
    use std::sync::OnceLock;

    // Cache the compiled schema to avoid repeated compilation
    static COMPILED_SCHEMA: OnceLock<std::result::Result<jsonschema::JSONSchema, String>> =
        OnceLock::new();

    let compiled_schema = COMPILED_SCHEMA.get_or_init(|| {
        // Generate schema for AccountRegistry
        let schema = schema_for!(AccountRegistry);
        let schema_json = serde_json::to_value(&schema)
            .map_err(|e| format!("Failed to serialize schema: {}", e))?;

        // Compile and cache the schema
        jsonschema::JSONSchema::compile(&schema_json)
            .map_err(|e| format!("Failed to compile schema: {}", e))
    });

    let compiled_schema = match compiled_schema {
        Ok(schema) => schema,
        Err(err) => {
            return Err(Error::Validation(format!(
                "Schema compilation failed: {}",
                err
            )));
        }
    };

    // Convert registry to JSON for validation
    let registry_json = serde_json::to_value(registry).map_err(|e| {
        Error::Validation(format!(
            "Failed to serialize registry for validation: {}",
            e
        ))
    })?;

    // Validate using the cached compiled schema
    let validation_result = compiled_schema.validate(&registry_json);
    if let Err(errors) = validation_result {
        let error_messages: Vec<String> = errors.map(|e| e.to_string()).collect();
        return Err(Error::Validation(format!(
            "Schema validation failed: {}",
            error_messages.join(", ")
        )));
    }

    // Additional semantic validation
    for account in &registry.accounts {
        if account.name.is_empty() {
            return Err(Error::Validation(
                "Account name cannot be empty".to_string(),
            ));
        }

        // Validate account name format (reuse existing validation)
        crate::validation::validate_account_name(&account.name)?;

        // Ensure created time is not in the future (basic sanity check)
        let now = chrono::Utc::now();
        if account.created > now + chrono::Duration::hours(1) {
            return Err(Error::Validation(format!(
                "Account '{}' created time is too far in the future",
                account.name
            )));
        }

        // Ensure last_used is not before created
        if account.last_used < account.created {
            return Err(Error::Validation(format!(
                "Account '{}' last_used time is before created time",
                account.name
            )));
        }
    }

    Ok(())
}

/// Save the account registry to disk.
///
/// `accounts.toml` is a single file shared by every credential writer in every
/// process — `ah agent start` marks the selected account as used on each launch,
/// and two parallel launches are a supported workflow. The rename below is
/// atomic, but staging is not: without serialization two writers interleave
/// their writes into the staging file and then both publish, so the registry
/// that lands on disk can be a mixture of both (or truncated), and the next
/// [`load_registry`] fails. Two defences, because either alone is incomplete:
///
/// * The whole stage-and-publish window is held under the crate's advisory
///   credential-file lock ([`lock_credential_file`]), which already carries the
///   correct cross-platform contention classification and retry deadline.
/// * The staging path is unique per writer ([`credential_temp_file_path`]),
///   so a crashed writer cannot leave debris that a later writer adopts, and a
///   hypothetical writer that bypasses the lock still cannot corrupt ours.
pub async fn save_registry(config: &CredentialsConfig, registry: &AccountRegistry) -> Result<()> {
    // Ensure directories exist
    ensure_credentials_dirs(config).await?;

    let accounts_file = config.accounts_file()?;
    let content = toml::to_string_pretty(registry)?;

    // Serialize the entire read-modify-publish window against other writers.
    // Held until this function returns, i.e. past the rename.
    let _lock = lock_credential_file(&accounts_file).await?;

    // Stage into a writer-unique temporary file, then rename for atomicity.
    let temp_file = credential_temp_file_path(&accounts_file)?;
    match stage_and_publish_registry(&temp_file, &accounts_file, content.as_bytes()).await {
        Ok(()) => Ok(()),
        Err(error) => {
            // Best-effort cleanup so a failed save leaves no debris behind; the
            // cleanup result is deliberately discarded so it cannot mask `error`.
            let _ = async_fs::remove_file(&temp_file).await;
            Err(error)
        }
    }
}

/// Edit `accounts.toml` in place: `edit` receives the registry as parsed from
/// the file and the file's format-preserving document
/// ([`toml_edit::Document`]), and changes the document. Returns `edit`'s
/// result, or `None` when there is no registry file.
///
/// Unlike [`load_registry`] followed by [`save_registry`], the whole
/// read-modify-publish window is held under the registry lock, so a writer
/// that saves while the edit runs is never overwritten by a stale copy: its
/// save either lands before the edit reads, or waits for the edit to publish.
/// And unlike a typed save, the file keeps every byte the edit does not
/// change: comments, layout, and fields this build does not know (written by
/// a newer Agent Harbor), which a typed round trip would drop. The typed
/// registry is parsed without [`load_registry`]'s stale-account cleanup, so
/// `registry.accounts[i]` is the `i`-th `[[accounts]]` entry of the document;
/// an edit that must agree with what readers see applies
/// [`check_registry_as_loaded`] and skips the accounts
/// [`crate::validation::is_stale_account`] names. Nothing is written when the
/// document is unchanged.
pub(crate) async fn edit_registry_document<T>(
    config: &CredentialsConfig,
    edit: impl FnOnce(&AccountRegistry, &mut toml_edit::Document) -> T,
) -> Result<Option<T>> {
    let accounts_file = config.accounts_file()?;
    // Held until this function returns, i.e. past the rename.
    let _lock = lock_credential_file(&accounts_file).await?;
    let content = match async_fs::read_to_string(&accounts_file).await {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::Io(error)),
    };
    let registry: AccountRegistry = toml::from_str(&content)?;
    let mut document: toml_edit::Document = content
        .parse()
        .map_err(|error| Error::Config(format!("parse {}: {error}", accounts_file.display())))?;
    let outcome = edit(&registry, &mut document);
    let edited = document.to_string();
    if edited != content {
        let temp_file = credential_temp_file_path(&accounts_file)?;
        if let Err(error) =
            stage_and_publish_registry(&temp_file, &accounts_file, edited.as_bytes()).await
        {
            // Best-effort cleanup, as in `save_registry`.
            let _ = async_fs::remove_file(&temp_file).await;
            return Err(error);
        }
    }
    Ok(Some(outcome))
}

/// The `index`-th account of an `accounts.toml` document, whether the
/// accounts are written as `[[accounts]]` tables or as an inline array; the
/// document-side counterpart of `registry.accounts[index]` inside an
/// [`edit_registry_document`] edit. `None` when there is no such entry or it
/// is not a table.
/// Set `browser_profile` of the account `name` of `agent` under the registry
/// lock, editing that one key in place, so an update made by another process
/// meanwhile (a held refresh recording its outcome) is never overwritten by a
/// stale copy of the entry. Returns whether the account exists.
pub async fn record_browser_profile(
    config: &CredentialsConfig,
    name: &str,
    agent: &crate::types::AgentSoftware,
    profile: &str,
) -> Result<bool> {
    let edited = edit_registry_document(config, |registry, document| {
        let Some(index) = registry.accounts.iter().position(|account| {
            account.name == name
                && &account.agent == agent
                && !crate::validation::is_stale_account(account)
        }) else {
            return Ok(false);
        };
        if registry.accounts[index].browser_profile.as_deref() == Some(profile) {
            return Ok(true);
        }
        let account = registry_document_account_mut(document, index).ok_or_else(|| {
            Error::Config(format!(
                "accounts.toml: account entry {index} is not a table"
            ))
        })?;
        account.insert("browser_profile", toml_edit::value(profile));
        Ok(true)
    })
    .await?;
    edited.unwrap_or(Ok(false))
}

pub(crate) fn registry_document_account_mut(
    document: &mut toml_edit::Document,
    index: usize,
) -> Option<&mut dyn toml_edit::TableLike> {
    use toml_edit::{Item, TableLike, Value};
    match document.get_mut("accounts") {
        Some(Item::ArrayOfTables(tables)) => {
            tables.get_mut(index).map(|table| table as &mut dyn TableLike)
        }
        Some(Item::Value(Value::Array(array))) => array
            .get_mut(index)
            .and_then(Value::as_inline_table_mut)
            .map(|table| table as &mut dyn TableLike),
        _ => None,
    }
}

/// Write `content` to `temp_file` with private permissions and publish it at
/// `accounts_file` with an atomic rename. Callers must hold the registry lock
/// and are responsible for removing `temp_file` when this returns an error.
async fn stage_and_publish_registry(
    temp_file: &Path,
    accounts_file: &Path,
    content: &[u8],
) -> Result<()> {
    // Staged with mode 0600, set on the file's own handle before any content.
    write_private_temp_file(temp_file, content).await?;

    // Atomic rename
    async_fs::rename(temp_file, accounts_file).await?;

    Ok(())
}

/// Get the credential file path for an account.
///
/// The new layout stores credentials as: `keys/{account_name}/{agent}.{ext}`
/// This allows the same account name to hold credentials for multiple agents.
pub fn credential_file_path(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
) -> Result<std::path::PathBuf> {
    validate_account_name(account_name)?;
    validate_agent_type(agent)?;

    let keys_dir = config.keys_dir()?;
    let extension = if encrypted { "enc" } else { "json" };
    let agent_filename = agent.cli_arg(); // e.g., "codex", "claude", "cursor"
    Ok(keys_dir.join(account_name).join(format!("{}.{}", agent_filename, extension)))
}

/// Path to a credential vault object, honoring its credential-kind scope (M1).
///
/// This is the enforcement point for the shareable-vs-per-executor rule:
///
/// * **Shared** kinds ([`CredentialKind::StaticKey`],
///   [`CredentialKind::LongLivedIssuedToken`]) resolve to a single fleet-wide
///   object at `keys/{account}/{agent}.{ext}` — the *same* path for every
///   executor, so there is exactly one object. Any `executor` argument is
///   deliberately ignored: a shared object is one-per-fleet by definition.
/// * **Executor-scoped** kinds ([`CredentialKind::RotatingToken`],
///   [`CredentialKind::BrowserSession`]) resolve to
///   `keys/{account}/executors/{executor}/{agent}.{ext}`. Because the executor
///   id is part of the path, one executor can never *name* another executor's
///   file, and omitting the executor is a hard error rather than a silent
///   fall back to a shared path (which would let a rotating token leak).
///
/// [`CredentialKind`]: crate::kind::CredentialKind
/// [`CredentialKind::StaticKey`]: crate::kind::CredentialKind::StaticKey
/// [`CredentialKind::LongLivedIssuedToken`]: crate::kind::CredentialKind::LongLivedIssuedToken
/// [`CredentialKind::RotatingToken`]: crate::kind::CredentialKind::RotatingToken
/// [`CredentialKind::BrowserSession`]: crate::kind::CredentialKind::BrowserSession
pub fn scoped_credential_file_path(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    kind: crate::kind::CredentialKind,
    executor: Option<&crate::kind::ExecutorId>,
    encrypted: bool,
) -> Result<std::path::PathBuf> {
    validate_account_name(account_name)?;
    validate_vault_object_agent_type(agent)?;

    let keys_dir = config.keys_dir()?;
    let extension = if encrypted { "enc" } else { "json" };
    let agent_filename = agent.cli_arg();
    let file = format!("{}.{}", agent_filename, extension);

    if kind.requires_executor_scope() {
        // A rotating token / browser session is owned by exactly one executor.
        // Refuse to compute a path without one — never fall back to the shared
        // object, which is the leak this rule exists to prevent.
        let executor = executor.ok_or_else(|| {
            Error::ScopeViolation(format!(
                "credential kind {} is executor-scoped and requires an executor id",
                kind.as_str()
            ))
        })?;
        Ok(keys_dir.join(account_name).join("executors").join(executor.as_str()).join(file))
    } else {
        // Shared object: one per fleet, identical path for every executor.
        Ok(keys_dir.join(account_name).join(file))
    }
}

/// Write a credential vault object at its kind-scoped path (M1).
///
/// Enforces the same scope rule as [`scoped_credential_file_path`]. The data is
/// written with strict `0600` permissions via the shared atomic-write path.
pub async fn write_scoped_credential(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    kind: crate::kind::CredentialKind,
    executor: Option<&crate::kind::ExecutorId>,
    encrypted: bool,
    data: &[u8],
) -> Result<std::path::PathBuf> {
    ensure_credentials_dirs(config).await?;
    let path = scoped_credential_file_path(config, account_name, agent, kind, executor, encrypted)?;
    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }
    let _lock = lock_credential_file(&path).await?;
    atomic_write_private_file(&path, data).await?;
    Ok(path)
}

/// Read a credential vault object from its kind-scoped path (M1).
///
/// For an executor-scoped kind this only ever reads the requested executor's
/// object — there is no path by which executor B's read resolves executor A's
/// file. A missing object is reported as [`Error::AccountNotFound`] so callers
/// can distinguish "no credential for this executor yet" from a corrupt file.
pub async fn read_scoped_credential(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    kind: crate::kind::CredentialKind,
    executor: Option<&crate::kind::ExecutorId>,
    encrypted: bool,
) -> Result<Vec<u8>> {
    let path = scoped_credential_file_path(config, account_name, agent, kind, executor, encrypted)?;
    if encrypted {
        // See `read_account_credentials`.
        crate::passphrase_change::recover_interrupted_change(config)?;
    }
    match async_fs::read(&path).await {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Error::AccountNotFound(format!(
            "no {} credential for account {:?}{}",
            kind.as_str(),
            account_name,
            executor.map(|id| format!(" on executor {:?}", id.as_str())).unwrap_or_default()
        ))),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Write credentials for an account respecting the account's encryption flag.
pub async fn write_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
    data: &serde_json::Value,
    passphrase: Option<&str>,
    kdf_params: Option<KdfParams>,
) -> Result<std::path::PathBuf> {
    let _lock = lock_account_credentials(config, account).await?;
    write_account_credentials_while_locked(config, account, data, passphrase, kdf_params).await
}

/// [`write_account_credentials`] for a caller that already holds the
/// account's credential-file lock ([`lock_account_credentials`]), for
/// example to re-read, decide and write in one critical section.
pub async fn write_account_credentials_while_locked(
    config: &CredentialsConfig,
    account: &Account,
    data: &serde_json::Value,
    passphrase: Option<&str>,
    kdf_params: Option<KdfParams>,
) -> Result<std::path::PathBuf> {
    if account.encrypted {
        let pass = passphrase
            .ok_or_else(|| Error::Encryption("Passphrase required for encrypted account".into()))?;
        let ciphertext = encrypt_credential_data(data, pass, kdf_params)?;
        write_credential_file_while_locked(config, &account.name, &account.agent, true, &ciphertext)
            .await
    } else {
        let bytes = serde_json::to_vec(data)?;
        write_credential_file_while_locked(config, &account.name, &account.agent, false, &bytes)
            .await
    }
}

/// An exclusive advisory lock on one credential file (the sibling
/// `.<file>.lock`), released when dropped. Every process that rewrites the
/// file takes it, so writers serialize across processes.
pub struct CredentialFileLock(std::fs::File);

impl std::fmt::Debug for CredentialFileLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CredentialFileLock")
    }
}

impl Drop for CredentialFileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

/// How long [`lock_account_credentials`] waits for another holder before it
/// fails with [`std::io::ErrorKind::TimedOut`]. Work done under the lock must
/// stay well below this bound, or waiters time out (the remote LLM proxy
/// bounds its provider call by it, `specs/Remote-LLM-Proxy-Held-Logins.md` § Refreshing a
/// held login).
pub const CREDENTIAL_LOCK_WAIT: Duration = CREDENTIAL_LOCK_TIMEOUT;

/// Take the cross-process lock on `account`'s credential file, waiting at
/// most [`CREDENTIAL_LOCK_WAIT`]. Exported for the remote LLM proxy, which
/// holds it for a whole refresh of a held login so that no other process
/// refreshes (or rewrites) the same login meanwhile.
pub async fn lock_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
) -> Result<CredentialFileLock> {
    ensure_credentials_dirs(config).await?;
    let credential_path =
        credential_file_path(config, &account.name, &account.agent, account.encrypted)?;
    let parent = credential_path
        .parent()
        .ok_or_else(|| Error::PermissionDenied(credential_path.clone()))?;
    create_dir_with_permissions(parent, 0o700).await?;
    lock_credential_file(&credential_path).await
}

/// Take the cross-process lock on the login file at `path` (the sibling
/// `.<file>.lock`), waiting at most [`CREDENTIAL_LOCK_WAIT`]: the held-login
/// lock of a login kept outside the registry's credential files, such as a
/// cloud account's `<config dir>/.credentials.json`, which every process
/// that refreshes or rewrites that login takes. The claim of a banked reset
/// is sent under it (`crate::claude_reset_claim`), so it never races a
/// refresh of the same login.
pub async fn lock_login_file(path: &Path) -> Result<CredentialFileLock> {
    lock_credential_file(path).await
}

pub(crate) async fn lock_credential_file(path: &Path) -> Result<CredentialFileLock> {
    let credential_path = path.to_path_buf();
    let file_name = credential_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::PermissionDenied(credential_path.clone()))?;
    let lock_path = credential_path.with_file_name(format!(".{file_name}.lock"));

    tokio::task::spawn_blocking(move || {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        }
        let file = options.open(&lock_path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::PermissionDenied(lock_path));
        }
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;

        let deadline = Instant::now() + CREDENTIAL_LOCK_TIMEOUT;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => break,
                Err(error) if is_lock_contention(&error) => {
                    if Instant::now() >= deadline {
                        return Err(Error::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timed out waiting for credential file lock",
                        )));
                    }
                    std::thread::sleep(CREDENTIAL_LOCK_RETRY_INTERVAL);
                }
                Err(error) => return Err(Error::Io(error)),
            }
        }
        Ok(CredentialFileLock(file))
    })
    .await
    .map_err(|error| {
        Error::Io(std::io::Error::other(format!(
            "credential lock task failed: {error}"
        )))
    })?
}

/// Read credentials for an account, decrypting when necessary.
pub async fn read_account_credentials(
    config: &CredentialsConfig,
    account: &Account,
    passphrase: Option<&str>,
) -> Result<serde_json::Value> {
    let path = credential_file_path(config, &account.name, &account.agent, account.encrypted)?;

    if !path.exists() {
        return Err(Error::FileCorruption(path));
    }

    if account.encrypted {
        // A vault passphrase change interrupted by a process is finished or
        // rolled back before an encrypted file is read (CRED-AREQ12).
        crate::passphrase_change::recover_interrupted_change(config)?;
    }
    let bytes = async_fs::read(&path).await?;

    if account.encrypted {
        let pass = passphrase
            .ok_or_else(|| Error::Encryption("Passphrase required for encrypted account".into()))?;
        decrypt_credential_data(&bytes, pass)
    } else {
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// Write credential payload to disk with strict permissions (0600)
pub async fn write_credential_file(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
    data: &[u8],
) -> Result<std::path::PathBuf> {
    ensure_credentials_dirs(config).await?;
    let path = credential_file_path(config, account_name, agent, encrypted)?;
    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }
    let _lock = lock_credential_file(&path).await?;
    write_credential_file_while_locked(config, account_name, agent, encrypted, data).await
}

async fn write_credential_file_while_locked(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
    data: &[u8],
) -> Result<std::path::PathBuf> {
    // Ensure directory structure exists
    ensure_credentials_dirs(config).await?;

    let path = credential_file_path(config, account_name, agent, encrypted)?;

    let keys_dir = config.keys_dir()?;
    create_dir_with_permissions(&keys_dir, 0o700).await?;

    if let Some(parent) = path.parent() {
        create_dir_with_permissions(parent, 0o700).await?;
    }

    atomic_write_private_file(&path, data).await?;

    Ok(path)
}

/// Write `data` to `path` atomically with mode `0600`: a writer-unique
/// temporary file, `fsync`, rename over `path`, then `fsync` of the directory
/// (unix), so a crash leaves either the old or the new content, never a torn
/// file. Refuses to replace a symlink or a non-regular file.
pub async fn atomic_write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    reject_unsafe_existing_file(path)?;
    let temp_path = credential_temp_file_path(path)?;
    write_private_temp_file(&temp_path, data).await?;
    if let Err(e) = async_fs::rename(&temp_path, &path).await {
        let _ = async_fs::remove_file(&temp_path).await;
        return Err(Error::Io(e));
    }

    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = parent.to_path_buf();
        tokio::task::spawn_blocking(move || fs::File::open(parent)?.sync_all())
            .await
            .map_err(|error| {
                Error::Io(std::io::Error::other(format!(
                    "credential directory sync task failed: {error}"
                )))
            })??;
    }

    Ok(())
}

pub(crate) fn credential_temp_file_path(path: &Path) -> Result<std::path::PathBuf> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::PermissionDenied(path.to_path_buf()))?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    Ok(path.with_file_name(format!(
        ".{file_name}.{}.{}.{:016x}.tmp",
        std::process::id(),
        timestamp,
        rand::random::<u64>()
    )))
}

fn reject_unsafe_existing_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::PermissionDenied(path.to_path_buf()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Create `path` (which must not exist) with mode `0600` and write `data` to
/// it, synced: the staging file of an atomic replace.
///
/// `open(2)` creates the file with `0600` narrowed by the umask, never wider,
/// and the mode is then set to exactly `0600` on the open handle (`fchmod(2)`)
/// before a byte is written, so a restrictive umask cannot leave the owner
/// without write access either. The file is never reachable through any other
/// mode, and a rename publishes it with this one.
pub(crate) async fn write_private_temp_file(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = async_fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).await?;

    #[cfg(unix)]
    if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o600)).await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }

    if let Err(e) = file.write_all(data).await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }
    if let Err(e) = file.flush().await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }
    if let Err(e) = file.sync_all().await {
        let _ = async_fs::remove_file(path).await;
        return Err(Error::Io(e));
    }

    Ok(())
}

/// Check if a credential file exists for an account
pub async fn credential_file_exists(
    config: &CredentialsConfig,
    account_name: &str,
    agent: &crate::types::AgentSoftware,
    encrypted: bool,
) -> Result<bool> {
    let path = credential_file_path(config, account_name, agent, encrypted)?;
    Ok(path.exists())
}

/// Clean up stale temporary directories
/// Removes temp directories older than the specified age in seconds
pub async fn cleanup_temp_dirs(config: &CredentialsConfig, max_age_seconds: u64) -> Result<()> {
    let temp_dir = config.temp_dir()?;

    if !temp_dir.exists() {
        return Ok(());
    }

    let mut entries = async_fs::read_dir(&temp_dir).await?;
    let now = std::time::SystemTime::now();

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();

        // Only process directories
        if !path.is_dir() {
            continue;
        }

        // Check if directory is older than max_age_seconds
        if let Ok(metadata) = entry.metadata().await {
            if let Ok(modified) = metadata.modified() {
                if let Ok(age) = now.duration_since(modified) {
                    if age.as_secs() > max_age_seconds {
                        // Remove the stale directory
                        if let Err(e) = async_fs::remove_dir_all(&path).await {
                            tracing::warn!(
                                "Failed to remove stale temp dir {}: {}",
                                path.display(),
                                e
                            );
                        } else {
                            tracing::debug!("Removed stale temp dir: {}", path.display());
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
fn validate_private_dir(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_private_file(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o177 != 0 {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_private_tree(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(Error::PermissionDenied(path.to_path_buf()));
    }
    if metadata.is_dir() {
        validate_private_dir(path)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            validate_private_tree(&entry.path())?;
        }
        return Ok(());
    }
    if metadata.is_file() {
        return validate_private_file(path);
    }
    Err(Error::PermissionDenied(path.to_path_buf()))
}

/// Validate that all required directories and files have correct permissions
pub async fn validate_permissions(config: &CredentialsConfig) -> Result<()> {
    let dirs = vec![
        config.storage_dir()?,
        config.keys_dir()?,
        config.temp_dir()?,
    ];

    for dir in dirs {
        if !dir.exists() {
            return Err(Error::DirectoryNotAccessible(dir));
        }

        #[cfg(unix)]
        {
            validate_private_dir(&dir)?;
        }

        #[cfg(not(unix))]
        {
            // For non-Unix platforms, we can't enforce Unix-style permissions
            // Log a warning but continue validation since we at least verified the directory exists
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for directory: {}",
                dir.display()
            );
            // Continue to next directory instead of failing
        }
    }

    // Validate credential files under keys/ (if any)
    let keys_dir = config.keys_dir()?;
    if keys_dir.exists() {
        #[cfg(unix)]
        {
            validate_private_tree(&keys_dir)?;
        }

        #[cfg(not(unix))]
        {
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for credential tree: {}",
                keys_dir.display()
            );
        }
    }

    // Also validate accounts.toml if it exists
    let accounts_file = config.accounts_file()?;
    if accounts_file.exists() {
        #[cfg(unix)]
        {
            validate_private_file(&accounts_file)?;
        }

        #[cfg(not(unix))]
        {
            tracing::warn!(
                "Permission validation not fully supported on non-Unix platforms for file: {}",
                accounts_file.display()
            );
            // Continue validation since we at least verified the file exists
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;

    /// A real contended `try_lock_exclusive` must be classified as contention on
    /// every platform, and a genuine failure must not be.
    ///
    /// This pins the platform difference that `is_lock_contention` exists for:
    /// on Windows the contention error is `ERROR_LOCK_VIOLATION`, which `std`
    /// decodes to `Uncategorized`, so a `WouldBlock`-only test would make every
    /// contended credential lock a hard failure rather than a retry.
    #[test]
    fn contended_advisory_lock_is_classified_as_contention_not_failure() {
        let log = TestLog::new("credential_lock_contention_classification");
        let directory = tempfile::TempDir::new().expect("create lock directory");
        let lock_path = directory.path().join(".credentials.json.lock");

        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file for the holder");
        let contender = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open lock file for the contender");

        holder.try_lock_exclusive().expect("uncontended lock must be granted");
        let error = contender
            .try_lock_exclusive()
            .expect_err("a second exclusive lock on a held file must fail");
        assert!(
            is_lock_contention(&error),
            "contended lock reported kind {:?} / os error {:?}, which the retry loop would treat as a hard failure",
            error.kind(),
            error.raw_os_error()
        );

        assert!(
            !is_lock_contention(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            "a permission failure must not be retried as contention"
        );

        // The assertion above only covers a *synthetic* error, which carries no
        // `raw_os_error()`. That alone does not pin the predicate as narrow: a
        // predicate broadened to "any OS-level error is contention" still
        // satisfies it. Pin the real codes too, because misclassifying one of
        // these would make the retry loop spin for CREDENTIAL_LOCK_TIMEOUT and
        // then report a timeout, discarding the genuine cause.
        #[cfg(windows)]
        let hard_failures: &[(i32, &str)] = &[
            (5, "ERROR_ACCESS_DENIED"),
            (2, "ERROR_FILE_NOT_FOUND"),
            (6, "ERROR_INVALID_HANDLE"),
            (112, "ERROR_DISK_FULL"),
            (123, "ERROR_INVALID_NAME"),
            (1224, "ERROR_USER_MAPPED_FILE"),
        ];
        #[cfg(unix)]
        let hard_failures: &[(i32, &str)] = &[
            (libc::EACCES, "EACCES"),
            (libc::ENOENT, "ENOENT"),
            (libc::EBADF, "EBADF"),
            (libc::ENOSPC, "ENOSPC"),
            (libc::EROFS, "EROFS"),
        ];
        for (raw, name) in hard_failures {
            let hard = std::io::Error::from_raw_os_error(*raw);
            assert!(
                !is_lock_contention(&hard),
                "{name} ({raw}) was classified as lock contention, so a genuine failure \
                 would be retried for {CREDENTIAL_LOCK_TIMEOUT:?} and then reported as a \
                 timeout instead of as {hard}"
            );
        }

        fs2::FileExt::unlock(&holder).expect("release the holder lock");
        contender.try_lock_exclusive().expect("lock must be grantable once released");
        fs2::FileExt::unlock(&contender).expect("release the contender lock");
        log.append("contended advisory lock classified as contention on this platform");
    }

    /// Concurrent `save_registry` writers must never publish a mixed registry,
    /// and must never fail because another writer moved their staging file.
    ///
    /// `accounts.toml` is written on the ordinary launch path (`ah agent start`
    /// marks the selected account as used), and two parallel `ah task` launches
    /// are supported, so this is reachable in normal operation rather than
    /// theoretical. The pre-fix implementation staged every writer through one
    /// fixed `accounts.tmp` with no lock, which fails in two observable ways:
    ///
    /// * the first writer's `rename` moves the shared staging file away, so a
    ///   second writer's `rename` reports `NotFound` and `save_registry`
    ///   returns `Err` even though nothing is actually wrong; and
    /// * two writers' bytes interleave in the shared staging file, and the
    ///   atomic rename then publishes the mixture, after which `load_registry`
    ///   fails — which for an explicit `--account` now fails closed.
    ///
    /// Real OS threads with real file I/O are used deliberately: the defect is
    /// in the file operations themselves, so a simulated interleaving would not
    /// reproduce it.
    #[test]
    fn concurrent_save_registry_publishes_exactly_one_writers_registry() {
        const WRITERS: usize = 6;
        const ITERATIONS: usize = 40;
        const ACCOUNTS_PER_WRITER: usize = 40;

        let log = TestLog::new("concurrent_save_registry");
        let storage = tempfile::TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..Default::default()
        };
        let accounts_file = config.accounts_file().expect("resolve accounts.toml path");

        // Give every writer a differently sized registry so that a torn or
        // interleaved publication cannot coincidentally equal a legitimate one.
        let payloads: Vec<(usize, AccountRegistry, String)> = (0..WRITERS)
            .map(|writer| {
                let mut registry = AccountRegistry::new();
                for index in 0..(writer + 1) * ACCOUNTS_PER_WRITER {
                    registry.add_account(Account::new(
                        format!("w{writer}-account-{index}"),
                        crate::types::AgentSoftware::Codex,
                    ));
                }
                let encoded = toml::to_string_pretty(&registry).expect("serialize registry");
                (writer, registry, encoded)
            })
            .collect();
        let expected: Vec<&str> = payloads.iter().map(|(_, _, text)| text.as_str()).collect();

        let start = std::sync::Barrier::new(WRITERS + 1);
        let finished = std::sync::atomic::AtomicBool::new(false);
        let violations: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

        std::thread::scope(|scope| {
            // Watch the published file while the writers run: with a serialized
            // stage-and-publish window it can only ever be readable as exactly
            // one writer's registry.
            let observer = scope.spawn(|| {
                start.wait();
                while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                    // A failed read (e.g. a momentary sharing conflict with the
                    // rename on Windows) is not a violation; unexpected *bytes*
                    // are.
                    if let Ok(bytes) = fs::read(&accounts_file) {
                        let observed = String::from_utf8_lossy(&bytes);
                        if !expected.iter().any(|candidate| *candidate == observed) {
                            violations.lock().expect("record violation").push(format!(
                                "accounts.toml was observed holding {} bytes matching no writer's \
                                 registry (expected one of {:?} bytes); this is a mixed or torn \
                                 publication",
                                bytes.len(),
                                expected.iter().map(|text| text.len()).collect::<Vec<_>>()
                            ));
                            return;
                        }
                    }
                    std::thread::yield_now();
                }
            });

            let writers: Vec<_> = payloads
                .iter()
                .map(|(writer, registry, _)| {
                    let config = &config;
                    let start = &start;
                    let violations = &violations;
                    scope.spawn(move || {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .build()
                            .expect("build writer runtime");
                        start.wait();
                        for iteration in 0..ITERATIONS {
                            if let Err(error) = runtime.block_on(save_registry(config, registry)) {
                                violations.lock().expect("record violation").push(format!(
                                    "writer {writer} iteration {iteration}: save_registry failed \
                                     under concurrency: {error}"
                                ));
                            }
                        }
                    })
                })
                .collect();

            for writer in writers {
                writer.join().expect("writer thread panicked");
            }
            finished.store(true, std::sync::atomic::Ordering::Relaxed);
            observer.join().expect("observer thread panicked");
        });

        let violations = violations.into_inner().expect("collect violations");
        assert!(
            violations.is_empty(),
            "{} concurrent writers of accounts.toml raced: {:#?}",
            WRITERS,
            violations
        );

        let published = fs::read(&accounts_file).expect("read the published registry");
        let published = String::from_utf8(published).expect("published registry must be UTF-8");
        assert!(
            expected.iter().any(|candidate| *candidate == published),
            "the published registry is not byte-identical to any single writer's registry \
             ({} bytes, expected one of {:?})",
            published.len(),
            expected.iter().map(|text| text.len()).collect::<Vec<_>>()
        );
        let parsed: AccountRegistry =
            toml::from_str(&published).expect("published registry must parse as TOML");
        assert!(
            payloads
                .iter()
                .any(|(_, registry, _)| registry.accounts.len() == parsed.accounts.len()),
            "published registry holds {} accounts, which matches no writer",
            parsed.accounts.len()
        );

        // A unique staging path plus cleanup on the error paths means no writer
        // may leave staging debris behind.
        let debris: Vec<String> = fs::read_dir(storage.path())
            .expect("list the credentials storage directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            debris.is_empty(),
            "concurrent saves left staging debris behind: {debris:?}"
        );

        log.append(format!(
            "{WRITERS} writers x {ITERATIONS} saves published {} bytes intact",
            published.len()
        ));
    }

    /// A registry that is present but cannot be stat-ed must be reported as an
    /// error, never silently substituted by an *empty* registry.
    ///
    /// `load_registry` used `Path::exists()` to decide "is there a registry
    /// yet?". `Path::exists()` is `metadata().is_ok()`, so it answers *false*
    /// for permission denied, for a symlink/reparse loop and for I/O failures —
    /// not only for genuine absence. Each of those produced `Ok(empty)`: a
    /// phantom inventory for a store that is really there.
    ///
    /// The user-visible consequence is in ah-cli. `resolve_account`'s explicit
    /// `--account` guard (commit `3d48bd312`) fails closed only on `Err`, so a
    /// phantom empty registry sails past it into account lookup, misses, and
    /// reports "Account 'x' not found. Run 'ah credentials list'" — directing
    /// the user to inspect a registry that exists and that they cannot read.
    ///
    /// Genuine absence must keep returning `Ok(empty)`; that is the documented
    /// first-run behaviour and is asserted here first so that the fix cannot be
    /// mistaken for "propagate every stat failure".
    #[tokio::test]
    async fn unreadable_registry_is_an_error_not_a_phantom_empty_registry() {
        let log = TestLog::new("unreadable_registry_is_not_empty");

        // Genuine absence: still `Ok(empty)`.
        let storage = tempfile::TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..Default::default()
        };
        let accounts_file = config.accounts_file().expect("resolve accounts.toml path");
        assert!(
            !accounts_file.exists(),
            "fixture must start without a registry"
        );
        assert!(
            load_registry(&config)
                .await
                .expect("a genuinely absent registry must stay a successful empty load")
                .is_empty(),
            "an absent registry must still load as empty; log: {}",
            log.path().display()
        );

        // A registry path that is present but unresolvable. A symlink loop is
        // the portable way to make `metadata()` fail with something other than
        // `NotFound` while nothing is actually missing: `exists()` reports
        // `false` here, which is precisely the misreading being fixed.
        let looped = accounts_file.with_extension("toml.loop");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&looped, &accounts_file)
            .and_then(|()| std::os::unix::fs::symlink(&accounts_file, &looped));
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&looped, &accounts_file)
            .and_then(|()| std::os::windows::fs::symlink_file(&accounts_file, &looped));

        match linked {
            Ok(()) => {
                assert!(
                    !accounts_file.exists(),
                    "the loop fixture must be one `exists()` calls false; log: {}",
                    log.path().display()
                );
                let error = load_registry(&config)
                    .await
                    .expect_err("a present but unresolvable registry must not load as empty");
                assert_ne!(
                    error.public_classification(),
                    "not found",
                    "an unresolvable registry must not be classified as absent: {error}; log: {}",
                    log.path().display()
                );
                log.append(format!(
                    "unresolvable registry reported as {}",
                    error.public_classification()
                ));
                fs::remove_file(&accounts_file).expect("remove loop link");
                fs::remove_file(&looped).expect("remove loop link");
            }
            Err(error) => {
                // Creating a symlink needs Developer Mode or
                // SeCreateSymbolicLinkPrivilege on Windows; unix always allows
                // it, so there a failure is a real fault and must not pass.
                if !cfg!(windows) {
                    panic!(
                        "creating a symlink loop must succeed on this platform: {error}; log: {}",
                        log.path().display()
                    );
                }
                log.append(format!(
                    "symlink loop unavailable on this host ({error}); relying on the \
                     unresolvable-path case below"
                ));
            }
        }

        // A path the platform cannot even express. This runs everywhere,
        // including a Windows host that refuses to create symlinks, and pins
        // the same branch: a non-`NotFound` stat failure is an error, not an
        // empty registry.
        let unresolvable = CredentialsConfig {
            storage_path: Some(std::path::PathBuf::from("credentials\0storage")),
            ..Default::default()
        };
        let error = load_registry(&unresolvable)
            .await
            .expect_err("a registry path that cannot be resolved must not load as empty");
        assert_ne!(
            error.public_classification(),
            "not found",
            "an unresolvable registry path must not be classified as absent: {error}; log: {}",
            log.path().display()
        );

        // The literal defect: a registry whose directory denies access. Only
        // unix can construct this — on Windows `CreateFileW` with a zero
        // desired-access mask succeeds against a full DENY ACE, so `metadata()`
        // does not fail there and the case is unreachable rather than untested.
        // `root` bypasses the mode bits, so a root test runner cannot build it
        // either.
        #[cfg(unix)]
        {
            if unsafe { libc::geteuid() } == 0 {
                log.append("running as root: permission-denied case is not constructible");
            } else {
                let denied = tempfile::TempDir::new().expect("create denied storage directory");
                let config = CredentialsConfig {
                    storage_path: Some(denied.path().to_path_buf()),
                    ..Default::default()
                };
                fs::write(config.accounts_file().unwrap(), "accounts = []")
                    .expect("write a real registry that will become unreadable");
                fs::set_permissions(denied.path(), fs::Permissions::from_mode(0o000))
                    .expect("drop all permissions on the storage directory");

                let outcome = load_registry(&config).await;

                // Restore before any assertion so a failure cannot leave an
                // undeletable temporary directory behind.
                fs::set_permissions(denied.path(), fs::Permissions::from_mode(0o700))
                    .expect("restore permissions on the storage directory");

                let error =
                    outcome.expect_err("an unreadable registry must not load as an empty registry");
                assert_eq!(
                    error.public_classification(),
                    "permission denied",
                    "an unreadable registry must be reported as such, not as absent: {error}; \
                     log: {}",
                    log.path().display()
                );
                log.append("unreadable registry reported as permission denied");
            }
        }

        log.append("absent registry loads empty; present-but-unreadable registries fail loudly");
    }

    /// A credential directory another user owns is refused with an error that
    /// says whose it is, and is left exactly as it was: this user cannot make
    /// it owner-only, and its owner could open it again at any time
    /// (audit-mgr #638). The same directory, as its owner sees it, is
    /// tightened to 0700.
    ///
    /// The other user is a uid other than the directory's owner, passed for
    /// the effective uid production code reads: a real directory of another
    /// user's cannot be made without privileges.
    #[cfg(unix)]
    #[test]
    fn a_credential_directory_another_user_owns_is_refused_and_left_untouched() {
        use crate::umask_test::mode_of;
        use std::os::unix::fs::MetadataExt as _;

        let log = TestLog::new("private_dir_of_another_user_refused");
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("credentials");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let owner = fs::symlink_metadata(&dir).unwrap().uid();
        let other_user = owner.wrapping_add(1);

        let error = secure_private_dir(&dir, 0o700, other_user)
            .expect_err("a directory of another user's must be refused");
        log.append(format!("refusal: {error}"));
        match &error {
            Error::Io(io) => {
                assert_eq!(io.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
                let message = io.to_string();
                assert!(
                    message.contains(&format!("belongs to uid {owner}")),
                    "{message}"
                );
                assert!(
                    message.contains(&format!("(uid {other_user})")),
                    "{message}"
                );
            }
            other => panic!("expected a permission refusal, got {other:?}"),
        }
        assert_eq!(error.public_classification(), "permission denied");
        assert_eq!(
            mode_of(&dir),
            0o755,
            "a refused directory must be left untouched"
        );

        secure_private_dir(&dir, 0o700, owner).unwrap();
        assert_eq!(
            mode_of(&dir),
            0o700,
            "the owner's own directory is tightened"
        );
    }

    /// A symbolic link or a file where a credential directory belongs is
    /// refused, and the link is not followed: the directory it points to keeps
    /// its mode.
    #[cfg(unix)]
    #[test]
    fn a_link_or_a_file_in_place_of_a_credential_directory_is_refused() {
        use crate::umask_test::mode_of;
        use std::os::unix::fs::MetadataExt as _;

        let log = TestLog::new("private_dir_link_or_file_refused");
        let scratch = tempfile::tempdir().unwrap();
        let target = scratch.path().join("elsewhere");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let owner = fs::symlink_metadata(&target).unwrap().uid();
        let link = scratch.path().join("credentials-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let file = scratch.path().join("credentials-file");
        fs::write(&file, b"").unwrap();

        for path in [&link, &file] {
            let outcome = secure_private_dir(path, 0o700, owner);
            log.append(format!("{}: {outcome:?}", path.display()));
            assert!(
                matches!(&outcome, Err(Error::PermissionDenied(refused)) if refused == path),
                "{}: {outcome:?}",
                path.display()
            );
        }
        assert_eq!(mode_of(&target), 0o755, "the link must not be followed");
    }
}
