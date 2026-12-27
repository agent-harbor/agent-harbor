// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User preferences endpoints
//!
//! Stores user preferences in local JSON files. Single-user mode keeps the
//! legacy `~/.config/agent-harbor/preferences.json` location, while
//! multi-tenant mode keeps one document per organization AND authenticated
//! user: `<root>/<org>/users/<user component>.json` (see
//! [`user_document_component`]). A caller with no user identity is the
//! deployment owner and has a document of its own. The organization-level
//! files of the earlier layout (`<root>/<org>/preferences.json`) are neither
//! read, copied nor deleted.

use crate::ServerResult;
use crate::config::{DeploymentMode, ServerConfig};
use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_rest_api_contract::{UpdatePreferencesRequest, UserPreferences, UserVoicePreferences};
use axum::{Extension, Json, extract::State};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes the read-merge-write of a `PUT`, so two concurrent updates of one
/// document both land (neither merges onto a stale read). The critical section
/// is a few small synchronous file operations, so one process-wide lock is
/// enough and different users' updates are not noticeably serialized.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Longest user id (in UTF-8 bytes) stored as its own hex spelling. The file
/// name `x-<hex>.json` must stay within the 255-byte limit of common
/// filesystems: 2 + 2 * 100 + 5 = 207.
const MAX_INLINE_USER_ID_BYTES: usize = 100;

/// Document name of a caller with no user identity (the deployment owner).
/// The encoded user documents start with `x-` or `h-`, so no user id can
/// produce this name.
const OWNER_DOCUMENT: &str = "deployment-owner";

const PREFERENCES_PATH_ENV: &str = "AH_USER_PREFERENCES_PATH";

/// Resolve the preferences file path.
///
/// Uses the `dirs` crate to locate the platform config directory
/// (`~/.config` on Linux/macOS, `%APPDATA%` on Windows) and appends
/// `agent-harbor/preferences.json`.
fn single_user_preferences_path() -> Result<PathBuf, ServerError> {
    if let Some(path) = std::env::var_os(PREFERENCES_PATH_ENV) {
        return Ok(PathBuf::from(path));
    }

    let config_dir = dirs::config_dir().ok_or_else(|| {
        ServerError::Internal("Unable to determine user config directory".to_string())
    })?;
    Ok(config_dir.join("agent-harbor").join("preferences.json"))
}

/// Encode an authenticated user id as ONE path component (without extension).
///
/// Properties the preferences root relies on:
/// - It never contains a separator, `.` or `..`: the output alphabet is
///   `[a-z0-9-]`, so an id such as `../x` or `a/b` cannot leave the root.
/// - It is injective, so no two users share a document: ids up to
///   [`MAX_INLINE_USER_ID_BYTES`] bytes are `x-` plus the LOWERCASE hex of
///   their UTF-8 bytes (reversible; `a_b`, `a/b` and `A` / `a` all differ), and
///   longer ids are `h-` plus the SHA-256 of the id in lowercase hex (a
///   cryptographic hash, collision-free in practice, and the distinct prefix
///   keeps the two forms apart). Hex is used instead of percent-encoding
///   because the latter needs upper-case escapes, and lower and upper case
///   collide on case-insensitive filesystems (macOS, Windows); here every
///   output is lower case, so distinct outputs stay distinct there too.
/// - The length is bounded (at most 66 characters for a hash, 202 for an
///   inline id), inside the 255-byte file name limit with the `.json` suffix.
///
/// An empty id is not an identity (it would otherwise alias the deployment
/// owner or a missing claim) and is refused.
fn user_document_component(user_id: &str) -> Result<String, ServerError> {
    if user_id.is_empty() {
        return Err(ServerError::BadRequest(
            "The authenticated user id is empty; user preferences cannot be stored".to_string(),
        ));
    }
    if user_id.len() <= MAX_INLINE_USER_ID_BYTES {
        Ok(format!("x-{}", hex::encode(user_id.as_bytes())))
    } else {
        Ok(format!(
            "h-{}",
            hex::encode(Sha256::digest(user_id.as_bytes()))
        ))
    }
}

fn multi_tenant_preferences_path(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    user_id: Option<&str>,
) -> Result<PathBuf, ServerError> {
    let storage_root = if let Some(recordings_dir) = &config.recordings_dir {
        recordings_dir.join("user-preferences")
    } else if let Some(path) = std::env::var_os(PREFERENCES_PATH_ENV) {
        let path = PathBuf::from(path);
        path.parent()
            .map(|parent| parent.join("tenant-preferences"))
            .unwrap_or_else(|| PathBuf::from(".ah").join("tenant-preferences"))
    } else {
        std::env::current_dir()
            .map_err(|e| {
                ServerError::Internal(format!("Unable to determine current directory: {e}"))
            })?
            .join(".ah")
            .join("user-preferences")
    };

    let component = match user_id {
        Some(user_id) => user_document_component(user_id)?,
        None => OWNER_DOCUMENT.to_string(),
    };
    Ok(storage_root
        .join(tenant_ctx.org_id().as_str())
        .join("users")
        .join(format!("{component}.json")))
}

fn preferences_path(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
) -> Result<PathBuf, ServerError> {
    match config.deployment_mode {
        DeploymentMode::SingleUser => single_user_preferences_path(),
        DeploymentMode::MultiTenant => {
            multi_tenant_preferences_path(config, tenant_ctx, principal.user_id.as_deref())
        }
    }
}

/// The preferences of user `user_id` of `tenant_ctx` (`None`: the deployment
/// owner's document), as [`read_preferences`] reads a caller's own; defaults
/// when there are none. For a server-side reader acting for that user, such
/// as the consent of a feedback request that names no session (q7): a
/// single-user server has one document, the owner's.
pub(crate) fn read_preferences_of(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    user_id: Option<&str>,
) -> Result<UserPreferences, ServerError> {
    let path = match config.deployment_mode {
        DeploymentMode::SingleUser => single_user_preferences_path()?,
        DeploymentMode::MultiTenant => multi_tenant_preferences_path(config, tenant_ctx, user_id)?,
    };
    let mut prefs = read_preferences_file(&path)?;
    overlay_local_default_set(config, &mut prefs)?;
    Ok(prefs)
}

/// Read the current preferences from disk, returning defaults when the file
/// does not yet exist.
pub(crate) fn read_preferences(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
) -> Result<UserPreferences, ServerError> {
    let path = preferences_path(config, tenant_ctx, principal)?;
    let mut prefs = read_preferences_file(&path)?;
    overlay_local_default_set(config, &mut prefs)?;
    Ok(prefs)
}

/// The preferences document at `path`; defaults when there is none.
fn read_preferences_file(path: &Path) -> Result<UserPreferences, ServerError> {
    if !path.exists() {
        return Ok(UserPreferences::default());
    }
    let data = std::fs::read_to_string(path)
        .map_err(|e| ServerError::Internal(format!("Failed to read preferences file: {}", e)))?;
    serde_json::from_str(&data)
        .map_err(|e| ServerError::Internal(format!("Failed to parse preferences file: {}", e)))
}

/// The dotted configuration key that holds the default auto-answer set on a
/// local server (`specs/Configuration.md` § `[manager]`, q7).
const LOCAL_DEFAULT_SET_KEY: &str = "manager.default-auto-answer";

/// On a local (single-user) server the user's default auto-answer set is
/// their configuration file's `[manager] default-auto-answer`, not a field of
/// the preferences document (`specs/REST-Service/API.md` § User Preferences,
/// q7, approved 2026-12-10): put it on `prefs`, whatever the document holds.
/// A multi-user server keeps it in the document and changes nothing.
fn overlay_local_default_set(
    config: &ServerConfig,
    prefs: &mut UserPreferences,
) -> Result<(), ServerError> {
    if matches!(config.deployment_mode, DeploymentMode::SingleUser) {
        prefs.manager_default_auto_answer = read_default_set_from(&local_config_path())?;
    }
    Ok(())
}

/// The user's configuration file, where every user-scope writer writes
/// (`config_core::paths::resolve_user_config_path`).
fn local_config_path() -> PathBuf {
    config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path())
}

/// `[manager] default-auto-answer` in the configuration file at `path`:
/// `None` when the file or the key is absent. A value that is not a list of
/// strings is an error naming the key and the file.
fn read_default_set_from(path: &Path) -> Result<Option<Vec<String>>, ServerError> {
    // With no home directory there is no user file (and reading its path fails
    // with "not a directory"), so the key is absent.
    if config_core::paths::is_no_home_user_config(path) {
        return Ok(None);
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ServerError::Internal(format!(
                "read {} for {LOCAL_DEFAULT_SET_KEY}: {error}",
                path.display()
            )));
        }
    };
    let document: toml::Value = toml::from_str(&text).map_err(|error| {
        ServerError::Internal(format!(
            "parse {} for {LOCAL_DEFAULT_SET_KEY}: {error}",
            path.display()
        ))
    })?;
    let Some(value) =
        document.get("manager").and_then(|manager| manager.get("default-auto-answer"))
    else {
        return Ok(None);
    };
    let not_a_list = || {
        ServerError::Internal(format!(
            "{LOCAL_DEFAULT_SET_KEY} in {} is not a list of auto-answer categories",
            path.display()
        ))
    };
    value
        .as_array()
        .ok_or_else(not_a_list)?
        .iter()
        .map(|entry| entry.as_str().map(str::to_string).ok_or_else(not_a_list))
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// Write `set` as `[manager] default-auto-answer` in the configuration file at
/// `path`, keeping the rest of the file as it is (`config_core::writer`).
fn write_default_set_to(path: &Path, set: &[String]) -> Result<(), ServerError> {
    let value = toml::Value::Array(set.iter().cloned().map(toml::Value::String).collect());
    config_core::writer::write_config_key(path, LOCAL_DEFAULT_SET_KEY, value).map_err(|error| {
        ServerError::Internal(format!(
            "write {LOCAL_DEFAULT_SET_KEY} to {}: {error:#}",
            path.display()
        ))
    })
}

/// Write preferences to disk, creating the parent directory if necessary.
fn write_preferences(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    prefs: &UserPreferences,
) -> Result<(), ServerError> {
    let path = preferences_path(config, tenant_ctx, principal)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            ServerError::Internal(format!("Failed to create preferences directory: {}", e))
        })?;
    }
    let data = serde_json::to_string_pretty(prefs)
        .map_err(|e| ServerError::Internal(format!("Failed to serialize preferences: {}", e)))?;
    // Write beside the document and rename over it: a crash or a full disk
    // mid-write leaves the previous document intact instead of a truncated one
    // that every later read would refuse to parse. The rename is atomic within
    // one directory (https://man7.org/linux/man-pages/man2/rename.2.html).
    let mut temp_name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    temp_name.push(format!(".tmp-{}", std::process::id()));
    let temp_path = path.with_file_name(temp_name);
    let result = std::fs::write(&temp_path, data).and_then(|()| std::fs::rename(&temp_path, &path));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(ServerError::Internal(format!(
            "Failed to write preferences file: {}",
            e
        )));
    }
    Ok(())
}

fn merge_voice_preferences(
    existing: &mut Option<UserVoicePreferences>,
    incoming: UserVoicePreferences,
) {
    let target = existing.get_or_insert_with(UserVoicePreferences::default);
    if incoming.audio_mode.is_some() {
        target.audio_mode = incoming.audio_mode;
    }
    if incoming.tts_engine_id.is_some() {
        target.tts_engine_id = incoming.tts_engine_id;
    }
    if incoming.tts_voice_id.is_some() {
        target.tts_voice_id = incoming.tts_voice_id;
    }
    if incoming.leader_phrase.is_some() {
        target.leader_phrase = incoming.leader_phrase;
    }
    if incoming.wake_phrase.is_some() {
        target.wake_phrase = incoming.wake_phrase;
    }
    if incoming.screen_context_mode.is_some() {
        target.screen_context_mode = incoming.screen_context_mode;
    }
    if incoming.always_on_enabled.is_some() {
        target.always_on_enabled = incoming.always_on_enabled;
    }
}

/// The default auto-answer set when the user has not set one (q7, the
/// operator, 2026-12-10): `all` without `product-decisions`, so a Manager
/// starts with broad rights the user narrows or widens.
pub(crate) const DEFAULT_AUTO_ANSWER: [&str; 4] =
    ["questions", "permissions", "feedback", "continue"];

/// The categories a default auto-answer set may name: the auto-answer
/// categories (`specs/Agent-Question-Automation.md` § Category values) and
/// `continue`, which that table also lists.
fn is_auto_answer_category(name: &str) -> bool {
    let name = name.trim().to_lowercase().replace('_', "-");
    name == "continue" || name.parse::<ah_domain_types::AutoAnswerCategory>().is_ok()
}

/// Refuse a default auto-answer set naming something that is not a category,
/// naming each one.
pub(crate) fn validate_default_auto_answer(set: &[String]) -> Result<(), String> {
    let unknown: Vec<&str> = set
        .iter()
        .map(String::as_str)
        .filter(|name| !is_auto_answer_category(name))
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "manager_default_auto_answer names {} that {} not an auto-answer category: {}",
            if unknown.len() == 1 {
                "a value"
            } else {
                "values"
            },
            if unknown.len() == 1 { "is" } else { "are" },
            unknown.join(", ")
        ))
    }
}

/// Whether the user's default auto-answer set (`preferences`, or the default
/// when it is unset) lets a Manager answer a feedback request that names no
/// session: it names `feedback` or `all`, and not only `none`.
pub(crate) fn default_set_allows_feedback(preferences: &UserPreferences) -> bool {
    let set: Vec<String> = match preferences.manager_default_auto_answer.as_deref() {
        Some(set) => set.iter().map(|name| name.trim().to_lowercase()).collect(),
        None => DEFAULT_AUTO_ANSWER.iter().map(|name| (*name).to_string()).collect(),
    };
    set.iter().any(|name| name == "feedback" || name == "all")
}

/// Whether `value` is a preference token: 1–64 characters of `[a-z0-9-]`
/// (specs/REST-Service/API.md § User Preferences).
fn is_preference_token(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Refuses a `PUT` whose `motion` or `motion_speed` is not a preference
/// token. The values themselves are opaque, as `theme`'s are: a value a newer
/// client adds is stored, and clients treat one they do not know as unset.
fn validate_preferences(incoming: &UserPreferences) -> Result<(), ServerError> {
    for (field, value) in [
        ("motion", &incoming.motion),
        ("motion_speed", &incoming.motion_speed),
    ] {
        if let Some(value) = value {
            if !is_preference_token(value) {
                return Err(ServerError::BadRequest(format!(
                    "{field} must be 1-64 characters of [a-z0-9-], not {value:?}"
                )));
            }
        }
    }
    Ok(())
}

fn merge_preferences(existing: &mut UserPreferences, incoming: UserPreferences) {
    if incoming.auto_show_inbox.is_some() {
        existing.auto_show_inbox = incoming.auto_show_inbox;
    }
    if incoming.agent_selection.is_some() {
        existing.agent_selection = incoming.agent_selection;
    }
    if incoming.theme.is_some() {
        existing.theme = incoming.theme;
    }
    if incoming.motion.is_some() {
        existing.motion = incoming.motion;
    }
    if incoming.motion_speed.is_some() {
        existing.motion_speed = incoming.motion_speed;
    }
    if incoming.open_ide_preference.is_some() {
        existing.open_ide_preference = incoming.open_ide_preference;
    }
    if incoming.show_real_cost.is_some() {
        existing.show_real_cost = incoming.show_real_cost;
    }
    if incoming.manager_default_auto_answer.is_some() {
        existing.manager_default_auto_answer = incoming.manager_default_auto_answer;
    }
    if let Some(voice_preferences) = incoming.voice_preferences {
        merge_voice_preferences(&mut existing.voice_preferences, voice_preferences);
    }
}

/// `GET /api/v1/user/preferences`
///
/// Returns the current user preferences. If no preferences file exists yet,
/// returns default values (all fields `None`).
#[utoipa::path(
    get,
    path = "/api/v1/user/preferences",
    responses(
        (status = 200, description = "Current user preferences", body = UserPreferences)
    )
)]
pub async fn get_preferences(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
) -> ServerResult<Json<UserPreferences>> {
    let prefs = read_preferences(&state.config, &tenant_ctx, &principal)?;
    Ok(Json(prefs))
}

/// `PUT /api/v1/user/preferences`
///
/// Merges the provided fields into the existing preferences. Fields that are
/// absent (`None` / not present in the JSON body) are left unchanged.
/// Returns the full merged preferences object.
#[utoipa::path(
    put,
    path = "/api/v1/user/preferences",
    request_body = UpdatePreferencesRequest,
    responses(
        (status = 200, description = "Updated user preferences", body = UserPreferences)
    )
)]
pub async fn update_preferences(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Json(body): Json<UpdatePreferencesRequest>,
) -> ServerResult<Json<UserPreferences>> {
    // A poisoned lock only means another request panicked mid-update; the
    // guarded state is the file system, so continuing is safe.
    if let Some(set) = body.preferences.manager_default_auto_answer.as_deref() {
        validate_default_auto_answer(set).map_err(ServerError::BadRequest)?;
    }
    validate_preferences(&body.preferences)?;
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    apply_update(&state.config, &tenant_ctx, &principal, body.preferences).map(Json)
}

/// Merge `incoming` into the caller's preferences and store them, answering
/// what the caller now has. On a local server the default auto-answer set
/// goes to the user's configuration file and never into the document
/// ([`overlay_local_default_set`]); a `PUT` that does not name it leaves the
/// file untouched. The caller holds [`WRITE_LOCK`].
fn apply_update(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    mut incoming: UserPreferences,
) -> Result<UserPreferences, ServerError> {
    let local = matches!(config.deployment_mode, DeploymentMode::SingleUser);
    if local {
        if let Some(set) = incoming.manager_default_auto_answer.take() {
            write_default_set_to(&local_config_path(), &set)?;
        }
    }
    let mut existing = read_preferences(config, tenant_ctx, principal)?;
    merge_preferences(&mut existing, incoming);
    let mut stored = existing.clone();
    if local {
        stored.manager_default_auto_answer = None;
    }
    write_preferences(config, tenant_ctx, principal, &stored)?;
    Ok(existing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{
        OpenIdePreference, VoiceAudioModePreference, VoiceScreenContextModePreference,
    };
    use serde_json::json;

    #[test]
    fn user_document_components_are_injective_single_safe_components() {
        let long_a = "a".repeat(MAX_INLINE_USER_ID_BYTES + 1);
        let long_b = format!("{}b", "a".repeat(MAX_INLINE_USER_ID_BYTES));
        let ids = [
            "../x",
            "a/b",
            "a_b",
            "a",
            "A",
            "..",
            ".",
            "a\\b",
            "caf\u{e9}",
            "cafe\u{301}",
            "\u{65e5}\u{672c}",
            "x-61",
            "h-00",
            "deployment-owner",
            "a b",
            "a\0b",
            &long_a,
            &long_b,
        ];
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            let component = user_document_component(id).expect("encodes");
            assert!(
                component
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{id:?} -> {component}"
            );
            assert!(component.len() + ".json".len() <= 255, "{id:?} too long");
            assert_ne!(component, OWNER_DOCUMENT);
            // Case-insensitive filesystems: the lower-cased spelling is the same
            // spelling, so distinct components stay distinct there.
            assert_eq!(component, component.to_lowercase());
            assert!(seen.insert(component), "collision for {id:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_caller_with_no_user_identity_is_the_deployment_owner() {
        let config = ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            recordings_dir: Some(PathBuf::from("/prefs-root")),
            ..ServerConfig::default()
        };
        let tenant = TenantContext::default();
        let owner = multi_tenant_preferences_path(
            &config,
            &tenant,
            AuthenticatedTenantPrincipal::default().user_id.as_deref(),
        )
        .expect("owner path");
        let user = multi_tenant_preferences_path(&config, &tenant, Some("deployment-owner"))
            .expect("user path");
        let org = tenant.org_id().as_str().to_string();
        assert_eq!(
            owner,
            PathBuf::from("/prefs-root/user-preferences")
                .join(&org)
                .join("users")
                .join("deployment-owner.json")
        );
        assert_ne!(owner, user, "a user named like the owner has another file");
        assert!(user.starts_with(PathBuf::from("/prefs-root/user-preferences").join(&org)));
    }

    /// A write goes to a temporary file that is renamed over the document; when
    /// the rename fails the temporary file is removed and the error surfaces.
    #[test]
    #[serial_test::parallel(env)]
    fn a_failed_write_leaves_no_temporary_file() {
        let root = tempfile::tempdir().expect("root");
        let config = ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            recordings_dir: Some(root.path().to_path_buf()),
            ..ServerConfig::default()
        };
        let tenant = TenantContext::default();
        let principal = AuthenticatedTenantPrincipal {
            user_id: Some("alice".to_string()),
            role: None,
        };
        let path = multi_tenant_preferences_path(&config, &tenant, principal.user_id.as_deref())
            .expect("path");
        // A directory where the document belongs makes the rename fail.
        std::fs::create_dir_all(&path).expect("directory in place of the document");
        let prefs = UserPreferences::default();
        assert!(matches!(
            write_preferences(&config, &tenant, &principal, &prefs),
            Err(ServerError::Internal(_))
        ));
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("parent"))
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(
            leftovers,
            vec![path.file_name().expect("name").to_os_string()]
        );

        // A successful write replaces the document and leaves nothing beside it.
        std::fs::remove_dir(&path).expect("remove directory");
        write_preferences(&config, &tenant, &principal, &prefs).expect("write");
        assert_eq!(
            std::fs::read_dir(path.parent().expect("parent")).expect("dir").count(),
            1
        );
        assert!(read_preferences(&config, &tenant, &principal).is_ok());
    }

    #[test]
    fn an_empty_user_id_is_refused() {
        assert!(matches!(
            user_document_component(""),
            Err(ServerError::BadRequest(_))
        ));
    }

    /// A single-user server's configuration, with the user's configuration
    /// file and preferences document in `dir` (`AH_HOME`,
    /// `AH_USER_PREFERENCES_PATH`), so no test touches the real ones.
    fn local_server_in(dir: &Path) -> ServerConfig {
        // Nextest runs each test in its own process, and these tests are
        // `serial(env)`, so the variables reach no other test.
        std::env::set_var("AH_HOME", dir);
        std::env::set_var(PREFERENCES_PATH_ENV, dir.join("preferences.json"));
        ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            ..ServerConfig::default()
        }
    }

    /// q7 on a local server: the default auto-answer set is the user's
    /// `[manager] default-auto-answer`. A `PUT` writes the key and keeps the
    /// rest of the file (another `[manager]` key, a comment); the preferences
    /// document never holds it, and a value left there is ignored; a `PUT`
    /// that does not name it leaves the file untouched; and the consent read
    /// of a request with no session ([`read_preferences_of`]) sees it.
    ///
    /// Fails if the set is stored in the document instead (the file stays
    /// as it was), or if a later unrelated `PUT` rewrites the file.
    #[test]
    #[serial_test::serial(env)]
    fn a_local_server_keeps_the_default_set_in_the_user_config_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = local_server_in(dir.path());
        let config_file = dir.path().join("config.toml");
        std::fs::write(
            &config_file,
            "# the user's own notes\n[manager]\nclaim-lifetime = \"5m\"\n",
        )
        .expect("seed the user's configuration file");
        // A value a document holds is not the local server's set.
        std::fs::write(
            dir.path().join("preferences.json"),
            r#"{"manager_default_auto_answer":["all"],"theme":"dark"}"#,
        )
        .expect("seed the preferences document");
        let tenant = TenantContext::default();
        let principal = AuthenticatedTenantPrincipal::default();
        assert_eq!(
            read_preferences(&config, &tenant, &principal)
                .expect("read")
                .manager_default_auto_answer,
            None,
            "the document's value is not the local set"
        );

        let answered = apply_update(
            &config,
            &tenant,
            &principal,
            UserPreferences {
                manager_default_auto_answer: Some(vec!["questions".to_string()]),
                ..UserPreferences::default()
            },
        )
        .expect("the PUT");
        assert_eq!(
            answered.manager_default_auto_answer,
            Some(vec!["questions".to_string()])
        );
        assert_eq!(answered.theme.as_deref(), Some("dark"));
        let written = std::fs::read_to_string(&config_file).expect("the configuration file");
        assert!(
            written.contains("default-auto-answer = [\"questions\"]"),
            "{written}"
        );
        assert!(written.contains("claim-lifetime = \"5m\""), "{written}");
        assert!(written.contains("# the user's own notes"), "{written}");
        let document =
            std::fs::read_to_string(dir.path().join("preferences.json")).expect("the document");
        assert!(
            !document.contains("manager_default_auto_answer"),
            "{document}"
        );

        // The consent read sees it.
        let of_owner = read_preferences_of(&config, &tenant, None).expect("read the owner's");
        assert_eq!(
            of_owner.manager_default_auto_answer,
            Some(vec!["questions".to_string()])
        );
        assert!(!default_set_allows_feedback(&of_owner));

        // An unrelated PUT leaves the file as it was.
        let before = std::fs::read_to_string(&config_file).expect("the configuration file");
        apply_update(
            &config,
            &tenant,
            &principal,
            UserPreferences {
                theme: Some("light".to_string()),
                ..UserPreferences::default()
            },
        )
        .expect("an unrelated PUT");
        assert_eq!(
            std::fs::read_to_string(&config_file).expect("the file"),
            before
        );
    }

    /// A `[manager] default-auto-answer` that is not a list of strings is an
    /// error naming the key, not a silent "unset" (which would consent to the
    /// broad default the user did not choose).
    #[test]
    #[serial_test::serial(env)]
    fn a_malformed_local_default_set_is_an_error_naming_it() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let config = local_server_in(dir.path());
        std::fs::write(
            dir.path().join("config.toml"),
            "[manager]\ndefault-auto-answer = \"feedback\"\n",
        )
        .expect("seed the user's configuration file");
        let error = read_preferences_of(&config, &TenantContext::default(), None)
            .expect_err("a string is not a list");
        assert!(
            error.to_string().contains("manager.default-auto-answer"),
            "{error}"
        );
    }

    /// q7's default auto-answer set: unset means `questions`, `permissions`,
    /// `feedback` and `continue`, so a request with no session may be
    /// answered; a set the user narrows without `feedback` (or `none`) may
    /// not; `all` may.
    ///
    /// Fails if the unset default is read as no consent, or if a narrowed set
    /// still lets the Manager answer.
    #[test]
    fn the_default_auto_answer_set_is_broad_until_the_user_narrows_it() {
        let with = |set: Option<&[&str]>| UserPreferences {
            manager_default_auto_answer: set.map(|set| set.iter().map(|s| s.to_string()).collect()),
            ..UserPreferences::default()
        };
        assert!(default_set_allows_feedback(&with(None)));
        assert!(default_set_allows_feedback(&with(Some(&["feedback"]))));
        assert!(default_set_allows_feedback(&with(Some(&["All"]))));
        assert!(!default_set_allows_feedback(&with(Some(&[
            "questions",
            "continue"
        ]))));
        assert!(!default_set_allows_feedback(&with(Some(&["none"]))));
        assert!(!default_set_allows_feedback(&with(Some(&[]))));
    }

    /// A `PUT` of a default auto-answer set takes the auto-answer categories
    /// and `continue`, and refuses anything else, naming each value.
    ///
    /// Fails if a typo is stored (and silently consents to nothing), or if a
    /// real category such as `product-decisions` is refused.
    #[test]
    fn the_default_auto_answer_set_takes_only_categories() {
        let set = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(
            validate_default_auto_answer(&set(&[
                "questions",
                "permissions",
                "feedback",
                "continue",
                "product_decisions",
                "safety-prompts",
                "all",
                "none",
            ]))
            .is_ok()
        );
        let refused = validate_default_auto_answer(&set(&["feedback", "feedbak", "everything"]))
            .expect_err("unknown values are refused");
        assert!(
            refused.contains("feedbak") && refused.contains("everything"),
            "{refused}"
        );
        assert!(!refused.contains("feedback,"), "{refused}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn merge_preferences_merges_voice_preferences_field_by_field() {
        let mut existing = UserPreferences {
            auto_show_inbox: Some(true),
            agent_selection: Some(json!({"agent": "codex"})),
            theme: Some("dark".to_string()),
            motion: Some("off".to_string()),
            motion_speed: Some("slow".to_string()),
            open_ide_preference: Some(OpenIdePreference::Cursor),
            show_real_cost: Some(false),
            manager_default_auto_answer: Some(vec!["questions".to_string()]),
            voice_preferences: Some(UserVoicePreferences {
                audio_mode: Some(VoiceAudioModePreference::AlwaysOn),
                tts_engine_id: Some("fixture-tts".to_string()),
                tts_voice_id: Some("fixture-voice".to_string()),
                leader_phrase: Some("Harbor".to_string()),
                wake_phrase: Some("please".to_string()),
                screen_context_mode: Some(VoiceScreenContextModePreference::Metadata),
                always_on_enabled: Some(true),
            }),
        };

        merge_preferences(
            &mut existing,
            UserPreferences {
                voice_preferences: Some(UserVoicePreferences {
                    tts_voice_id: Some("new-voice".to_string()),
                    screen_context_mode: Some(VoiceScreenContextModePreference::VisionSummary),
                    ..UserVoicePreferences::default()
                }),
                ..UserPreferences::default()
            },
        );

        assert_eq!(existing.auto_show_inbox, Some(true));
        assert_eq!(existing.show_real_cost, Some(false));
        assert_eq!(existing.theme.as_deref(), Some("dark"));
        assert_eq!(
            existing.open_ide_preference,
            Some(OpenIdePreference::Cursor)
        );
        let voice_preferences =
            existing.voice_preferences.expect("voice preferences should remain present");
        assert_eq!(
            voice_preferences.audio_mode,
            Some(VoiceAudioModePreference::AlwaysOn)
        );
        assert_eq!(
            voice_preferences.tts_engine_id.as_deref(),
            Some("fixture-tts")
        );
        assert_eq!(voice_preferences.tts_voice_id.as_deref(), Some("new-voice"));
        assert_eq!(voice_preferences.leader_phrase.as_deref(), Some("Harbor"));
        assert_eq!(voice_preferences.wake_phrase.as_deref(), Some("please"));
        assert_eq!(
            voice_preferences.screen_context_mode,
            Some(VoiceScreenContextModePreference::VisionSummary)
        );
        assert_eq!(voice_preferences.always_on_enabled, Some(true));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn merge_preferences_creates_voice_preferences_from_partial_update() {
        let mut existing = UserPreferences {
            theme: Some("system".to_string()),
            ..UserPreferences::default()
        };

        merge_preferences(
            &mut existing,
            UserPreferences {
                voice_preferences: Some(UserVoicePreferences {
                    audio_mode: Some(VoiceAudioModePreference::HoldToTalk),
                    always_on_enabled: Some(false),
                    ..UserVoicePreferences::default()
                }),
                ..UserPreferences::default()
            },
        );

        assert_eq!(existing.theme.as_deref(), Some("system"));
        let voice_preferences = existing
            .voice_preferences
            .expect("partial update should create voice preferences");
        assert_eq!(
            voice_preferences.audio_mode,
            Some(VoiceAudioModePreference::HoldToTalk)
        );
        assert_eq!(voice_preferences.always_on_enabled, Some(false));
        assert!(voice_preferences.tts_engine_id.is_none());
    }

    /// With no home directory a local server has no user configuration file,
    /// so its default auto-answer set is absent, not an error.
    #[test]
    #[serial_test::serial(env)]
    fn without_a_home_a_local_server_has_no_default_set() {
        // Nextest runs each test in its own process, and this one is
        // `serial(env)`, so the removals reach no other test.
        for name in [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "APPDATA",
            "AH_HOME",
            "AH_USER_CONFIG_LOCATION",
        ] {
            std::env::remove_var(name);
        }
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = config_core::paths::resolve_user_config_path(&dir.path().join("system.toml"));
        assert!(
            config_core::paths::is_no_home_user_config(&path),
            "{}",
            path.display()
        );
        assert!(
            matches!(read_default_set_from(&path), Ok(None)),
            "without a home the default set is absent"
        );
    }
}
