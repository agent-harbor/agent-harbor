// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive Login Request REST API endpoints (Interactive-Login-Requests M0)
//!
//! A `LoginRequest` is a first-class, top-level durable resource — the
//! login-specific sibling of the feedback request. These endpoints mirror the
//! feedback handlers (`handlers/feedback.rs`), with the difference that a login
//! request is addressable WITHOUT a task or session, so a bare `ah ask` can
//! raise and block on one. The status enum mirrors `FeedbackStatus` with
//! `Answered` replaced by `Completed`.
//!
//! Routes:
//! - POST   /api/v1/login-requests                 - Create login request
//! - POST   /api/v1/tasks/{id}/login-requests      - Create task-linked login request
//! - GET    /api/v1/login-requests                 - List login requests
//! - GET    /api/v1/login-requests/{id}            - Get login request details
//! - GET    /api/v1/login-requests/{id}/enrollment - Enrollment step status (metadata only)
//! - POST   /api/v1/login-requests/{id}/transition - Complete/withdraw/expire

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceKind, ViewerContext};
use ah_local_db::{
    CreateLoginRequestParams, LoginRequestFilter, LoginRequestId, LoginRequestRecord,
    LoginRequestStore, LoginStatus as DbLoginStatus, TenantContext,
};
use ah_rest_api_contract::{
    CreateLoginRequest, CreateLoginResponse, EnrollFactor, IssuedTokenCapability,
    KeepSignedInCapability, LoginAutonomy, LoginCapabilitiesResponse, LoginEnrollmentFactorStatus,
    LoginEnrollmentStatusResponse, LoginPurpose, LoginRequest as LoginRequestResponse,
    LoginRequestFilterQuery, LoginRequestLinks, LoginRequestListResponse,
    LoginStatus as ContractLoginStatus, LoginSurfaceResponse, LoginSurfaceViewerQuery,
    TransitionLoginRequest, TransitionLoginResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use tracing::warn;

/// Per-platform ownership of the auto-provisioned login-session process tree
/// (spawn / liveness / reap) — Login-Surface-Lifecycle.
mod surface_process;

/// The `onboardingMethods` catalog (specs/Account-Onboarding.md).
mod onboarding;
pub use onboarding::{
    RedactedToken, SubmissionError, SubmissionPlan, key_submission, submission_plan,
};

// =============================================================================
// Type conversions between ah_rest_api_contract and ah_local_db
// =============================================================================

/// Convert db `LoginStatus` to contract `LoginStatus`.
fn db_to_contract_status(s: &DbLoginStatus) -> ContractLoginStatus {
    match s {
        DbLoginStatus::Pending => ContractLoginStatus::Pending,
        DbLoginStatus::Completed => ContractLoginStatus::Completed,
        DbLoginStatus::Expired => ContractLoginStatus::Expired,
        DbLoginStatus::Withdrawn => ContractLoginStatus::Withdrawn,
    }
}

/// Convert contract `LoginStatus` to db `LoginStatus`.
fn contract_to_db_status(s: &ContractLoginStatus) -> DbLoginStatus {
    match s {
        ContractLoginStatus::Pending => DbLoginStatus::Pending,
        ContractLoginStatus::Completed => DbLoginStatus::Completed,
        ContractLoginStatus::Expired => DbLoginStatus::Expired,
        ContractLoginStatus::Withdrawn => DbLoginStatus::Withdrawn,
    }
}

// =============================================================================
// Helpers
// =============================================================================

/// Build the resource links for a login request.
fn build_login_links(id: &str) -> LoginRequestLinks {
    let base = format!("/api/v1/login-requests/{id}");
    LoginRequestLinks {
        self_link: base.clone(),
        transition: format!("{base}/transition"),
    }
}

/// Convert a `LoginRequestRecord` into a contract `LoginRequest` response.
fn record_to_response(record: &LoginRequestRecord) -> LoginRequestResponse {
    let id_str = record.id.0.to_string();
    let links = build_login_links(&id_str);
    LoginRequestResponse {
        id: id_str,
        provider: record.provider.clone(),
        status: db_to_contract_status(&record.status),
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        owner: record.owner.clone(),
        surface: record.surface.clone(),
        profile_path: record.profile_path.clone(),
        created_at: record.created_at.clone(),
        completed_at: record.completed_at.clone(),
        expires_at: record.expires_at.clone(),
        links,
    }
}

/// Parse a login request ID string into a `LoginRequestId`.
fn parse_login_id(login_id: &str) -> ServerResult<LoginRequestId> {
    login_id
        .parse::<i64>()
        .map(LoginRequestId)
        .map_err(|_| ServerError::BadRequest(format!("Invalid login request ID: '{login_id}'")))
}

/// Shared create path for both the top-level and task-linked create endpoints.
async fn create_login_request_inner(
    tenant_ctx: &TenantContext,
    state: &AppState,
    request: CreateLoginRequest,
) -> ServerResult<CreateLoginResponse> {
    request.validate_contract().map_err(ServerError::BadRequest)?;

    let params = CreateLoginRequestParams {
        provider: request.provider.clone(),
        task_id: request.task_id.clone(),
        session_id: request.session_id.clone(),
        // Per-request authorization (Interactive-Login-Requests M5, normative
        // decision 4 / §Per-request authorization): the request `owner` is bound
        // to the **authenticated principal** that raised it — the tenant resolved
        // by the tenant middleware — not an opaque client-supplied string. The
        // request-scoped `/novnc/{id}/…` proxy later enforces this exact identity
        // against the caller's authenticated tenant, so one tenant's login
        // surface is never reachable by another. The surface descriptor itself is
        // attached viewer-centrically when the Inbox item is opened (the
        // `/login-requests/{id}/surface` endpoint), not at raise time.
        owner: Some(tenant_ctx.org_id().as_str().to_string()),
        surface: None,
        profile_path: request.profile_path.clone(),
        expires_at: request.expires_at.clone(),
    };

    let store = LoginRequestStore::new(state.db.as_ref(), tenant_ctx);
    let record = store.create(&params).await?;

    // Persist the hard-credential enrollment intent (Hard-Credential-Enrollment
    // H1) as a request-scoped sidecar, so the completion driver (H3) knows what
    // to enroll (passkey / TOTP / email channel / issued token) and at what
    // autonomy. Written next to the surface registry; best-effort, so a write
    // failure never affects the create. Only persisted when the request asks for
    // something beyond a plain session-only login.
    persist_enrollment_intent(&record, &request);

    // Close the raise → provision loop (Credential-Automation M6): on a freshly
    // created Pending request, optionally spawn the interactive login surface so
    // the request-scoped `/novnc/{id}/` RemoteView the WebUI embeds actually has a
    // live wayvnc/Chromium upstream (otherwise the proxy 503s until an operator
    // runs `ah desktop login-session` by hand). Opt-in via `AH_LOGIN_AUTO_PROVISION`
    // (default OFF, so existing behavior and tests are unchanged); best-effort, so
    // a spawn failure never affects the create — the surface can still be
    // provisioned out-of-band.
    if matches!(record.status, DbLoginStatus::Pending) {
        maybe_auto_provision_login_surface(&record, tenant_ctx.org_id().as_str());
    }

    let id_str = record.id.0.to_string();
    Ok(CreateLoginResponse {
        id: id_str.clone(),
        provider: record.provider,
        status: db_to_contract_status(&record.status),
        links: build_login_links(&id_str),
    })
}

/// The hard-credential enrollment intent captured at raise time, persisted as a
/// request-scoped sidecar and consumed by the completion drivers
/// (`ah_credentials::enrollment::complete_login_enrollment`, M17).
///
/// The sidecar schema is owned by `ah-credentials` so the writer here and the
/// drivers there cannot drift; see
/// `specs/Hard-Credential-Enrollment-and-Transfer.md` §1.4–1.5.
pub use ah_credentials::enrollment::EnrollmentIntent;

/// The `ah-credentials` intent of a create request (the contract enums map
/// one-to-one onto the enrollment enums and `AutonomyLevel`).
fn enrollment_intent_of(
    record: &LoginRequestRecord,
    request: &CreateLoginRequest,
) -> EnrollmentIntent {
    use ah_credentials::enrollment::{EnrollFactor as Factor, EnrollPurpose};
    use ah_credentials::two_factor::AutonomyLevel;
    EnrollmentIntent {
        request_id: record.id.0.to_string(),
        provider: record.provider.clone(),
        account: String::new(),
        profile_path: record.profile_path.clone(),
        owner: record.owner.clone().unwrap_or_default(),
        purpose: match request.purpose {
            LoginPurpose::SessionOnly => EnrollPurpose::SessionOnly,
            LoginPurpose::PersistentAccount => EnrollPurpose::PersistentAccount,
            LoginPurpose::MintIssuedToken => EnrollPurpose::MintIssuedToken,
        },
        autonomy: match request.autonomy {
            LoginAutonomy::HumanAlways => AutonomyLevel::HumanAlways,
            LoginAutonomy::StoredFactors => AutonomyLevel::StoredFactors,
            LoginAutonomy::PlusEmail => AutonomyLevel::PlusEmail,
            LoginAutonomy::PlusSms => AutonomyLevel::PlusSms,
        },
        enroll: request
            .enroll
            .iter()
            .map(|factor| match factor {
                EnrollFactor::Passkey => Factor::Passkey,
                EnrollFactor::Totp => Factor::Totp,
                EnrollFactor::EmailChannel => Factor::EmailChannel,
            })
            .collect(),
    }
}

/// Persist the enrollment intent for a freshly-created request (best-effort).
fn persist_enrollment_intent(record: &LoginRequestRecord, request: &CreateLoginRequest) {
    let intent = enrollment_intent_of(record, request);
    if !intent.is_actionable() {
        return; // plain session-only login — nothing to enroll
    }
    let dir = ah_credentials::enrollment::default_intent_dir();
    // The metadata-only progress record the enrollment-status route serves.
    if let Err(e) = ah_credentials::enrollment_progress::persist_progress(
        &dir,
        &ah_credentials::enrollment_progress::EnrollmentProgress::for_intent(&intent),
    ) {
        tracing::warn!(
            request_id = %intent.request_id,
            error = %e,
            "failed to persist enrollment progress (non-fatal)"
        );
    }
    match ah_credentials::enrollment::persist_intent(&dir, &intent) {
        Ok(_) => tracing::info!(
            request_id = %intent.request_id,
            provider = %intent.provider,
            enroll = ?intent.enroll,
            "persisted hard-credential enrollment intent"
        ),
        Err(e) => tracing::warn!(
            request_id = %intent.request_id,
            error = %e,
            "failed to persist enrollment intent (non-fatal)"
        ),
    }
}

/// Load the enrollment intent for a request, if one was persisted.
pub fn load_enrollment_intent(request_id: &str) -> Option<EnrollmentIntent> {
    let dir = ah_credentials::enrollment::default_intent_dir();
    ah_credentials::enrollment::load_intent(&dir, request_id).ok().flatten()
}

/// Build the `ah desktop login-session` argument vector that provisions the
/// interactive login surface for `request_id`, keyed so the request-scoped
/// `/novnc/{request_id}/…` proxy resolves its wayvnc/noVNC upstream and the
/// `--owner` matches the request's authenticated tenant (the proxy's caller
/// check). Pure (no I/O) so the raise → provision contract is unit-tested
/// directly without spawning a desktop.
pub(crate) fn build_login_session_args(
    request_id: &str,
    owner: &str,
    provider: &str,
    browser: &str,
    novnc: &str,
) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "login-session".to_string(),
        "--request-id".to_string(),
        request_id.to_string(),
        "--owner".to_string(),
        owner.to_string(),
        "--service".to_string(),
        provider.to_string(),
        "--browser".to_string(),
        browser.to_string(),
        // Per-request loopback noVNC bind. The CLI default is a single shared
        // 127.0.0.1:6080, so two login-sessions (or a leaked one) collide on it
        // and the newer surface has no working noVNC bridge ("Failed to connect
        // to server" in the viewer). Giving each request its own free port keeps
        // concurrent and back-to-back logins independent; the actual bind is
        // recorded in the request's surface registry entry, which the
        // `/novnc/{id}/` proxy resolves.
        "--novnc".to_string(),
        novnc.to_string(),
    ]
}

/// Pick a free loopback TCP port for a per-request noVNC bind by briefly binding
/// `127.0.0.1:0` and reading back the assigned port. Falls back to the shared
/// default on failure (no worse than the previous behavior).
fn pick_free_novnc_endpoint() -> String {
    match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => match listener.local_addr() {
            Ok(addr) => format!("127.0.0.1:{}", addr.port()),
            Err(_) => "127.0.0.1:6080".to_string(),
        },
        Err(_) => "127.0.0.1:6080".to_string(),
    }
}

/// Best-effort, opt-in auto-provision of the interactive login surface for a
/// freshly-raised Pending request (see the call site in
/// [`create_login_request_inner`]).
///
/// Gated on `AH_LOGIN_AUTO_PROVISION=1`; the browser engine defaults to
/// `real-chromium` (overridable via `AH_LOGIN_AUTO_PROVISION_BROWSER`) since an
/// interactive provider login needs a real, non-Electron Chromium. The child is
/// the same `ah` binary running this server (`current_exe`), detached to outlive
/// the request — it holds the surface until the login completes, then tears it
/// down itself. Every failure is logged and swallowed.
fn maybe_auto_provision_login_surface(record: &LoginRequestRecord, owner: &str) {
    if !auto_provision_enabled() {
        return;
    }
    let login_id = record.id.0.to_string();
    let args = build_login_session_args(
        &login_id,
        owner,
        &record.provider,
        &auto_provision_browser(),
        &pick_free_novnc_endpoint(),
    );
    launch_surface_session(&login_id, &args, |_| Ok(()));
}

/// The `ah desktop login-session` argument vector that hosts the surface of an
/// **approval request** (APR-AREQ3): the same provider as a login surface (a
/// real Chromium under a nested compositor reached through the request-scoped
/// `/novnc/{request_id}/…` proxy), opened on the page the request prepared, as
/// an approval surface: its window is never captured, and the browser is
/// driven over the debugging pipe the daemon passes on file descriptors 3 and
/// 4 (`--cdp-pipe`), never over a debugging port (APR-AREQ6).
///
/// Its VNC server and noVNC bridge listen on the Unix-domain sockets `vnc` and
/// `novnc` in the request's owner-only socket directory
/// (`ah_domain_types::login_surface::prepare_approval_surface_socket_dir`),
/// never on a loopback TCP port, which every local user can open: the
/// daemon's credentialed `/novnc/{request_id}/…` proxy is the only way to the
/// page (APR-AREQ6).
///
/// The auto-provisioning that runs it is Unix-only; its argv test runs
/// everywhere.
#[cfg(any(unix, test))]
pub(crate) fn build_approval_surface_args(
    request_id: &str,
    owner: &str,
    url: &str,
    browser: &str,
    vnc: &std::path::Path,
    novnc: &std::path::Path,
) -> Vec<String> {
    let vnc = ah_domain_types::login_surface::unix_endpoint(vnc);
    let novnc = ah_domain_types::login_surface::unix_endpoint(novnc);
    // No `--service`: a URL surface has no provider, and the option is a closed
    // list of login providers.
    [
        "desktop",
        "login-session",
        "--request-id",
        request_id,
        "--owner",
        owner,
        "--browser",
        browser,
        "--vnc",
        &vnc,
        "--novnc",
        &novnc,
        "--url",
        url,
        "--approval-surface",
        "--cdp-pipe",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// Best-effort, opt-in provisioning of an approval request's surface, gated
/// like [`maybe_auto_provision_login_surface`] on `AH_LOGIN_AUTO_PROVISION=1`.
/// Every failure is logged and swallowed: the request stands without a live
/// surface, and the person can still decide it.
///
/// The daemon creates the surface browser's debugging pipe here (which also
/// makes the daemon non-dumpable, `ah_approval_surface::nodump`), passes the
/// browser's ends to the login-session on its file descriptors 3 and 4, and
/// keeps its own ends in `state.approval_surface_hosts`: the server that
/// guards the page is the only process that can drive it (APR-AREQ6).
pub(crate) fn maybe_auto_provision_approval_surface(
    state: &AppState,
    request_id: &str,
    owner: &str,
    url: &str,
) {
    if !auto_provision_enabled() {
        return;
    }
    #[cfg(unix)]
    {
        use ah_domain_types::login_surface as surfaces;
        // The remote view's sockets, in a directory only this user can enter
        // (APR-AREQ6: no loopback port another local user could open).
        if let Err(err) = surfaces::prepare_approval_surface_socket_dir(request_id) {
            warn!(login_id = %request_id, error = %err, "auto-provision: cannot prepare the surface's private socket directory");
            return;
        }
        let (Some(vnc), Some(novnc)) = (
            surfaces::approval_surface_vnc_socket(request_id),
            surfaces::approval_surface_novnc_socket(request_id),
        ) else {
            warn!(login_id = %request_id, "auto-provision: no socket path for the surface");
            return;
        };
        let args = build_approval_surface_args(
            request_id,
            owner,
            url,
            &auto_provision_browser(),
            &vnc,
            &novnc,
        );
        let (browser_ends, server_ends) = match ah_approval_surface::browser::debugging_pipe() {
            Ok(ends) => ends,
            Err(err) => {
                warn!(login_id = %request_id, error = %err, "auto-provision: cannot create the surface's debugging pipe");
                return;
            }
        };
        // The login-session only hands the ends on: it starts the browser on
        // them with the non-dumpable preload (`ChildPipeEnds::install`) and
        // makes itself non-dumpable first.
        let launched = launch_surface_session(request_id, &args, move |command| {
            browser_ends.pass_to(command);
            Ok(())
        });
        if launched {
            match ah_approval_surface::CdpConnection::open(server_ends) {
                Ok(connection) => state.approval_surface_hosts.register(request_id, connection),
                Err(err) => {
                    warn!(login_id = %request_id, error = %err, "auto-provision: cannot open the surface's debugging pipe")
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (state, owner, url);
        warn!(
            login_id = %request_id,
            "auto-provision: an approval surface needs a debugging pipe, which this platform's surface host does not have"
        );
    }
}

/// Whether surfaces are provisioned automatically (`AH_LOGIN_AUTO_PROVISION=1`).
fn auto_provision_enabled() -> bool {
    std::env::var("AH_LOGIN_AUTO_PROVISION").ok().as_deref() == Some("1")
}

/// The browser engine of an auto-provisioned surface: `real-chromium` unless
/// `AH_LOGIN_AUTO_PROVISION_BROWSER` says otherwise, since an interactive
/// session needs a real, non-Electron Chromium.
fn auto_provision_browser() -> String {
    std::env::var("AH_LOGIN_AUTO_PROVISION_BROWSER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "real-chromium".to_string())
}

/// Spawn `ah desktop login-session` with `args` for `request_id`, detached to
/// outlive the request: the child is the same `ah` binary running this server
/// (`current_exe`), and it holds the surface until the request ends, then tears
/// it down itself. `prepare` adds to the command before it is spawned (the
/// approval surface's debugging pipe). Every failure is logged and swallowed;
/// the answer says whether the child was started.
fn launch_surface_session(
    request_id: &str,
    args: &[String],
    prepare: impl FnOnce(&mut std::process::Command) -> std::io::Result<()>,
) -> bool {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            warn!(error = %err, "auto-provision: cannot resolve the ah binary path");
            return false;
        }
    };

    // Capture the login-session's stdout+stderr to a durable, per-request log
    // file rather than letting it inherit the daemon's fds (ephemeral, shared,
    // and lost on every daemon restart). This is the record of each desktop /
    // surface launch attempt — including the wayvnc compositor-attach errors —
    // so a failed launch is diagnosable after the fact.
    let log_path = login_session_log_path(request_id);
    // A `std` command so the platform launcher in `surface_process` can
    // take it as-is: Unix converts it to a reaped tokio child, Windows hands it
    // to the Job Object launcher, which only accepts `std::process::Command`.
    let mut command = login_session_command(&exe, args);
    // Force a DEDICATED nested compositor for the login surface. The daemon
    // usually runs inside the operator's graphical session, so it inherits a
    // `WAYLAND_DISPLAY`/`DISPLAY`; if the login-session inherits those too, its
    // `DisplaySession::ensure` reuses that ambient display and the RemoteView
    // then streams the whole multi-window host desktop (and Chromium opens as
    // just one more window on it). Clearing them makes the login-session spin up
    // its own headless Sway (single 1920x1080 kiosk output, `default_border
    // none`) so the viewer sees exactly one browser filling the surface.
    command.env_remove("WAYLAND_DISPLAY");
    command.env_remove("DISPLAY");
    if let Some(path) = &log_path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            if let (Ok(out), Ok(err)) = (file.try_clone(), file.try_clone()) {
                command
                    .stdout(std::process::Stdio::from(out))
                    .stderr(std::process::Stdio::from(err));
            }
        }
    }
    if let Err(err) = prepare(&mut command) {
        warn!(login_id = %request_id, error = %err, "auto-provision: cannot prepare `ah desktop login-session`");
        return false;
    }
    match start_login_surface(request_id, command) {
        Ok(()) => {
            tracing::info!(
                login_id = %request_id,
                log = ?log_path,
                "auto-provisioned interactive surface via `ah desktop login-session`"
            );
            true
        }
        Err(err) => {
            warn!(login_id = %request_id, error = %err, "auto-provision: failed to spawn `ah desktop login-session`");
            false
        }
    }
}

/// `ah desktop login-session`: it opens a third party's sign-in page in a browser,
/// reads no credential of the server's and does not call its API, so it inherits
/// none of them ([`ah_core::server_secrets`]).
fn login_session_command(exe: &std::path::Path, args: &[String]) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    ah_core::server_secrets::scrub_std(&mut command);
    command.args(args);
    command
}

/// Durable per-request log path for an auto-provisioned login-session. Under
/// `$AH_HOME/logs/` when `AH_HOME` is set, otherwise the system temp dir.
fn login_session_log_path(request_id: &str) -> Option<std::path::PathBuf> {
    // Guard against a request_id that could escape the directory.
    if request_id.is_empty()
        || request_id
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
    {
        return None;
    }
    let base = std::env::var_os("AH_HOME")
        .map(|h| std::path::PathBuf::from(h).join("logs"))
        .unwrap_or_else(std::env::temp_dir);
    Some(base.join(format!("login-session-{request_id}.log")))
}

// ===========================================================================
// Login surface lifecycle — heartbeat & idle reaping
// (specs/Login-Surface-Lifecycle.md)
// ===========================================================================

/// How often the idle-reap sweep runs.
const LOGIN_SURFACE_REAP_TICK: std::time::Duration = std::time::Duration::from_secs(15);

/// Default idle grace: a surface with no heartbeat for this long is reaped.
/// 90s ≫ the ~10s viewer heartbeat, so reloads/blips don't tear it down.
const LOGIN_SURFACE_IDLE_GRACE_MS: u64 = 90_000;

fn login_surface_idle_grace_ms() -> u64 {
    std::env::var("AH_LOGIN_SURFACE_IDLE_GRACE_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(LOGIN_SURFACE_IDLE_GRACE_MS)
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Request-scoped sidecar path `{registry}/login-{kind}-{id}`, directory-escape
/// safe. Lives alongside the surface registry entries.
fn surface_sidecar_path(kind: &str, request_id: &str) -> Option<std::path::PathBuf> {
    if request_id.is_empty()
        || request_id
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
        || request_id == ".."
        || request_id == "."
    {
        return None;
    }
    Some(ah_domain_types::login_surface::registry_dir().join(format!("login-{kind}-{request_id}")))
}

/// Record the login-session PID (also its process-group id, since it is a
/// session leader) so the reaper/teardown can signal it.
fn record_login_session_pid(request_id: &str, pid: u32) {
    if let Some(path) = surface_sidecar_path("pid", request_id) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, pid.to_string());
    }
}

// Only the Unix reaper signals by recorded PID; Windows reaps through the
// retained Job Object (see `surface_process`), so it never reads this back.
#[cfg(unix)]
fn read_login_session_pid(request_id: &str) -> Option<u32> {
    let path = surface_sidecar_path("pid", request_id)?;
    std::fs::read_to_string(&path).ok()?.trim().parse().ok()
}

/// Stamp `last_seen = now` for a request's surface (viewer liveness).
pub(crate) fn touch_surface_heartbeat(request_id: &str) {
    if let Some(path) = surface_sidecar_path("heartbeat", request_id) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, now_epoch_ms().to_string());
    }
}

fn read_surface_heartbeat_ms(request_id: &str) -> Option<u64> {
    let path = surface_sidecar_path("heartbeat", request_id)?;
    std::fs::read_to_string(&path).ok()?.trim().parse().ok()
}

fn clear_surface_sidecars(request_id: &str) {
    for kind in ["pid", "heartbeat"] {
        if let Some(path) = surface_sidecar_path(kind, request_id) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Launch a request's login-session as an owned, reapable process tree, then
/// record its PID and stamp the initial heartbeat (so a never-viewed surface is
/// reaped after the grace window). The child is detached from this request: it
/// holds the surface until the login completes and tears it down itself, and
/// the idle reaper / terminal transition reap it through
/// [`surface_process::terminate_tree`] otherwise.
fn start_login_surface(request_id: &str, command: std::process::Command) -> std::io::Result<()> {
    let pid = surface_process::spawn(request_id, command)?;
    record_login_session_pid(request_id, pid);
    touch_surface_heartbeat(request_id);
    Ok(())
}

/// Whether the request's login-session is still running — the respawn-on-view
/// decision in [`post_login_surface_heartbeat`].
pub(crate) fn login_session_alive(request_id: &str) -> bool {
    surface_process::is_alive(request_id)
}

/// Reap a request's surface: stop the login-session's whole process tree (see
/// [`surface_process::terminate_tree`] for the per-platform mechanism),
/// then remove the registry entry and the sidecars. Idempotent and best-effort.
pub(crate) async fn reap_login_surface(request_id: &str) {
    surface_process::terminate_tree(request_id).await;
    // Remove the registry entry (if the login-session didn't) + sidecars.
    if let Some(path) = ah_domain_types::login_surface::entry_path(request_id) {
        let _ = std::fs::remove_file(&path);
    }
    clear_surface_sidecars(request_id);
    // An approval surface's private sockets (APR-AREQ6), if it had them.
    ah_domain_types::login_surface::remove_approval_surface_socket_dir(request_id);
    tracing::info!(request_id, "reaped login surface");
}

/// One idle-reap pass: reap every surface whose heartbeat is older than the
/// grace window. Exposed as a seam so tests can drive a single deterministic
/// tick. Returns the ids reaped.
pub async fn run_login_surface_reap_sweep() -> Vec<String> {
    let grace = login_surface_idle_grace_ms();
    let now = now_epoch_ms();
    let dir = ah_domain_types::login_surface::registry_dir();
    let mut reaped = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return reaped;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        // Heartbeat sidecars are named `login-heartbeat-{id}`.
        let Some(id) = name.strip_prefix("login-heartbeat-") else {
            continue;
        };
        let last_seen = read_surface_heartbeat_ms(id).unwrap_or(0);
        if now.saturating_sub(last_seen) > grace {
            reap_login_surface(id).await;
            reaped.push(id.to_string());
        }
    }
    reaped
}

/// Spawn the idle-surface reaper (mirrors `spawn_auto_approval_reaper`): a
/// background task that reaps idle login surfaces every `LOGIN_SURFACE_REAP_TICK`.
pub fn spawn_login_surface_reaper() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(LOGIN_SURFACE_REAP_TICK);
        ticker.tick().await; // skip the immediate first tick
        loop {
            ticker.tick().await;
            let _ = run_login_surface_reap_sweep().await;
        }
    })
}

// ===========================================================================
// Login-request expiry (Credential-Automation M24)
// ===========================================================================

/// How often the login-request expiry sweep runs.
const LOGIN_REQUEST_EXPIRY_TICK: std::time::Duration = std::time::Duration::from_secs(30);

/// One expiry pass: transition overdue `pending` login requests to `expired`
/// (their `expires_at` is past `now`) and reap each one's surface, so a
/// `LoginRequest` is a properly-managed resource rather than a `pending` row that
/// lingers forever (a day-old pending request was being auto-resumed). Exposed as
/// a seam so tests can drive a deterministic `now`. Returns the expired ids.
///
/// Tenant-scoped to the default tenant (the single-tenant/self-hosted case, where
/// the reported bug lives). A cross-tenant global variant is a follow-up for the
/// hosted multi-tenant deployment.
pub async fn run_login_request_expiry_sweep_at(state: &AppState, now: String) -> Vec<String> {
    let tenant = TenantContext::default();
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let filter = LoginRequestFilter {
        kind: None,
        task_id: None,
        session_id: None,
        provider: None,
        status: Some(DbLoginStatus::Pending),
        limit: None,
        offset: None,
    };
    let pending = match store.list(&filter).await {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "login-request expiry sweep: list failed");
            return Vec::new();
        }
    };
    let mut expired = Vec::new();
    for rec in pending {
        let Some(exp) = rec.expires_at.as_deref() else {
            continue; // no bound ⇒ never expires
        };
        // ISO-8601 UTC millisecond strings compare lexicographically = chronologically.
        if exp >= now.as_str() {
            continue;
        }
        let id_str = rec.id.0.to_string();
        // An approval request or standing approval expires through its own
        // path: audited, and (for a request) its parked session released.
        if rec.kind != ah_local_db::RequestKind::Login {
            if super::approvals::expire_record(state, &tenant, &rec).await.is_some() {
                expired.push(id_str);
            }
            continue;
        }
        match store.transition(rec.id, DbLoginStatus::Expired).await {
            Ok(_) => {
                reap_login_surface(&id_str).await;
                expired.push(id_str);
            }
            Err(e) => {
                warn!(request_id = %id_str, error = %e, "login-request expiry: transition failed");
            }
        }
    }
    expired
}

/// Convenience wrapper using the current time.
pub async fn run_login_request_expiry_sweep(state: &AppState) -> Vec<String> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    run_login_request_expiry_sweep_at(state, now).await
}

/// Spawn the login-request expiry sweeper (mirrors `spawn_login_surface_reaper`):
/// ticks every `LOGIN_REQUEST_EXPIRY_TICK` and expires overdue pending requests.
pub fn spawn_login_request_expiry_sweeper(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(LOGIN_REQUEST_EXPIRY_TICK);
        ticker.tick().await; // skip the immediate first tick
        loop {
            ticker.tick().await;
            let _ = run_login_request_expiry_sweep(&state).await;
            // A granted step whose cancel window ran out runs on this tick too
            // (a read of the request settles it sooner).
            let _ = crate::handlers::approvals::run_granted_step_sweep_at(
                &state,
                chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            )
            .await;
        }
    })
}

/// POST /api/v1/login-requests/{id}/surface/heartbeat
///
/// Viewer liveness ping (Login-Surface-Lifecycle). While the WebUI surface panel
/// is mounted it calls this every ~10s. Each call stamps `last_seen = now` so the
/// idle reaper keeps the surface alive; if the request is still `pending` but the
/// surface was reaped (idle) or died, it re-provisions it. Tenant-scoped like the
/// `/novnc/{id}/` proxy: a request owned by another tenant is invisible (404).
pub async fn post_login_surface_heartbeat(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
) -> ServerResult<StatusCode> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);
    let record = store
        .get_login(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    // A terminal request has no live surface to keep warm — no-op.
    if record.is_terminal() {
        return Ok(StatusCode::NO_CONTENT);
    }

    touch_surface_heartbeat(&login_id);

    // Respawn-on-view: if the surface was reaped while idle (or died), bring it
    // back for the returning viewer. Gated by the same `AH_LOGIN_AUTO_PROVISION`
    // flag as the create-time spawn.
    if !login_session_alive(&login_id) {
        maybe_auto_provision_login_surface(&record, tenant_ctx.org_id().as_str());
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Deliver a synthetic "login completed / authenticated" message into the bound
/// session through the unified [`Session::deliver`] entry point, resuming a
/// login-parked session (Interactive-Login-Requests M4, normative decision 6).
///
/// This is the login-completion analog of
/// [`deliver_feedback_response_to_session`](super::feedback) : mirroring
/// `respond_to_feedback`'s completion→resume wiring, a `Pending → Completed`
/// transition delivers a synthetic authenticated message so a task-backed
/// requester parked via `Session::await_login` / `SessionEvent::LoginRequired`
/// resumes and retries the provider call. The deliverer is
/// [`SessionDeliverer::System`] — the completion is auto-detected by the
/// `verifyLogin` detector after the credential carry re-verifies against the
/// automation profile, not entered by a human — so Prevented-Halts accounting
/// reuses the existing `SessionResumed{deliverer}` field.
///
/// Best-effort: a login request with no bound session (a task-less `ah ask`,
/// which instead unblocks by long-polling the record) is a no-op here; a
/// delivery that cannot reach a backend is logged and ignored (the DB row and
/// the long-poll remain authoritative). This never runs for a non-`Completed`
/// terminal transition (`Withdrawn` / `Expired`), which the requester observes
/// as a clean failure.
async fn deliver_login_completion_to_session(state: &AppState, record: &LoginRequestRecord) {
    let Some(session_id) = record.session_id.clone() else {
        return;
    };

    // A synthetic system message telling the resumed process the login it parked
    // on is now complete and the automation profile is authenticated, so it may
    // retry the provider call.
    let message = format!(
        "Login to {} completed; the automation profile is authenticated. Retry the provider call.",
        record.provider
    );
    deliver_system_message_to_session(state, &session_id, &message, &record.id.0.to_string()).await;
}

/// Deliver `message` into `session_id` through the unified
/// [`Session::deliver`](ah_running_agent::Session::deliver) entry point with
/// [`SessionDeliverer::System`](ah_running_agent::SessionDeliverer), resuming a
/// session parked on a durable request (a login, an approval). `request_id`
/// only names the request in the log. Best-effort: a session that is gone or a
/// delivery that cannot reach a backend is logged and ignored, because the
/// request's row stays authoritative for a requester that polls it.
pub(crate) async fn deliver_system_message_to_session(
    state: &AppState,
    session_id: &str,
    message: &str,
    request_id: &str,
) {
    // Resolve the session's authoritative persisted status to route push-vs-resume.
    let status = match state.session_store.get_session(session_id).await {
        Ok(Some(internal)) => internal.session.status,
        Ok(None) => {
            warn!(session_id = %session_id, "request session not found; skipping delivery");
            return;
        }
        Err(err) => {
            warn!(session_id = %session_id, error = %err, "failed to load request session for delivery");
            return;
        }
    };

    if let Err(err) = crate::session_delivery::deliver_to_session(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        session_id,
        status,
        message,
        ah_running_agent::SessionDeliverer::System,
    )
    .await
    {
        warn!(
            session_id = %session_id,
            request_id = %request_id,
            error = %err,
            "failed to deliver a request's outcome through Session::deliver"
        );
    }
}

// =============================================================================
// Login Request Endpoints
// =============================================================================

/// Create a top-level login request (no task or session required).
///
/// POST /api/v1/login-requests
pub async fn create_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateLoginRequest>,
) -> ServerResult<Json<CreateLoginResponse>> {
    Ok(Json(
        create_login_request_inner(&tenant_ctx, &state, request).await?,
    ))
}

/// Create a task-linked login request.
///
/// POST /api/v1/tasks/{id}/login-requests
///
/// Mirrors `create_feedback_for_task`: the path task id is authoritative and
/// overrides any `task_id` in the body.
pub async fn create_login_request_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(mut request): Json<CreateLoginRequest>,
) -> ServerResult<Json<CreateLoginResponse>> {
    request.task_id = Some(task_id);
    Ok(Json(
        create_login_request_inner(&tenant_ctx, &state, request).await?,
    ))
}

/// List login requests, with optional filtering.
///
/// GET /api/v1/login-requests
pub async fn list_login_requests(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(filters): Query<LoginRequestFilterQuery>,
) -> ServerResult<Json<LoginRequestListResponse>> {
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let status_filter = filters.status.as_ref().and_then(|s| s.parse::<DbLoginStatus>().ok());

    let filter = LoginRequestFilter {
        kind: Some(ah_local_db::RequestKind::Login),
        task_id: filters.task_id.clone(),
        session_id: filters.session_id.clone(),
        provider: filters.provider.clone(),
        status: status_filter,
        limit: filters.limit,
        offset: filters.offset,
    };

    let records = store.list(&filter).await?;
    let total = records.len() as i64;
    let items: Vec<LoginRequestResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(LoginRequestListResponse { items, total }))
}

/// Get a specific login request.
///
/// GET /api/v1/login-requests/{id}
pub async fn get_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
) -> ServerResult<Json<LoginRequestResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let record = store
        .get_login(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    Ok(Json(record_to_response(&record)))
}

/// The enrollment step of a login request: which requested hard credentials
/// are pending, established or failed, and the command that runs them.
///
/// GET /api/v1/login-requests/{id}/enrollment
///
/// The ceremonies are deliberately not started from here. They need the
/// account's Agent Browser Profile, the fleet vault passphrase and a window
/// the developer sees, which belong to the host the developer is at, not to
/// this server (which may be remote); see `specs/Hard-Credential-Enrollment-
/// and-Transfer.md` § 1.5.2. The page shows
/// `ah credentials enroll --request <id>` and polls this route.
///
/// The record is metadata only (factor kinds and states). It is served to the
/// tenant that raised the request: the request is fetched through the
/// tenant-scoped store (another tenant gets `404`), and a progress record
/// naming a different owner is treated as absent.
pub async fn get_login_enrollment(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
) -> ServerResult<Json<LoginEnrollmentStatusResponse>> {
    use ah_credentials::enrollment_progress::{
        EnrollmentFactorKind, EnrollmentProgress, FactorState, load_progress,
    };

    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);
    store
        .get_login(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;
    let canonical_id = id.0.to_string();

    let dir = ah_credentials::enrollment::default_intent_dir();
    let progress = match load_progress(&dir, &canonical_id) {
        Ok(Some(progress)) => Some(progress),
        // A request raised before progress records existed: derive the
        // all-pending record from its intent.
        Ok(None) => load_enrollment_intent(&canonical_id)
            .as_ref()
            .map(EnrollmentProgress::for_intent),
        Err(e) => {
            tracing::warn!(request_id = %canonical_id, error = %e, "unreadable enrollment progress");
            None
        }
    };
    let owned = progress.filter(|progress| {
        progress.owner.is_empty() || progress.owner == tenant_ctx.org_id().as_str()
    });
    let Some(progress) = owned else {
        return Ok(Json(LoginEnrollmentStatusResponse {
            request_id: canonical_id,
            state: "none".to_string(),
            provider: String::new(),
            command: None,
            factors: Vec::new(),
        }));
    };

    let complete = progress.is_complete();
    let factors = progress
        .requested
        .iter()
        .map(|kind| LoginEnrollmentFactorStatus {
            factor: match kind {
                EnrollmentFactorKind::Passkey => "passkey",
                EnrollmentFactorKind::Totp => "totp",
                EnrollmentFactorKind::EmailChannel => "email_channel",
                EnrollmentFactorKind::SetupToken => "setup_token",
            }
            .to_string(),
            status: match progress.state_of(*kind) {
                FactorState::Pending => "pending",
                FactorState::Established => "established",
                FactorState::Failed => "failed",
            }
            .to_string(),
        })
        .collect();
    Ok(Json(LoginEnrollmentStatusResponse {
        command: (!complete).then(|| format!("ah credentials enroll --request {canonical_id}")),
        request_id: canonical_id,
        state: if complete { "complete" } else { "pending" }.to_string(),
        provider: progress.provider,
        factors,
    }))
}

/// Resolve the login surface a **viewer** should present, decided by the
/// viewer's environment rather than the requester's
/// (Interactive-Login-Requests M5, normative decision 5).
///
/// GET /api/v1/login-requests/{id}/surface
///
/// This is the surface-attach/open seam: when the WebUI opens a "LOGIN REQUIRED"
/// Inbox card it calls this with the viewer's context (`onAhHost` /
/// `hasLocalDisplay`), and is handed the viewer-appropriate surface — a
/// `RemoteView` request-scoped `/novnc/` handle for a remote/browser viewer (the
/// hosted common case, where the requester may be headless), or a `LocalDesktop`
/// window handoff only when the viewer is on the AH host with a usable display.
/// The surface KIND is therefore a function of *where the item is opened*, not
/// where the request was raised.
///
/// Per-request authorization (normative decision 4): the request is fetched
/// through the tenant-scoped store, so a caller in another tenant gets a `404`
/// and can never learn the surface — mirroring the owner check the
/// `/novnc/{id}/…` proxy enforces on the transport itself.
pub async fn get_login_surface(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
    Query(viewer): Query<LoginSurfaceViewerQuery>,
) -> ServerResult<Json<LoginSurfaceResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    // Tenant-scoped fetch: a request belonging to another tenant is invisible
    // (404), so a surface is never resolvable across tenants.
    let record = store
        .get_login(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    let viewer_ctx = ViewerContext {
        on_ah_host: viewer.on_ah_host,
        has_local_display: viewer.has_local_display,
    };
    let surface = LoginSurface::for_viewer(&login_id, &record.provider, viewer_ctx);

    let kind = match surface.kind {
        LoginSurfaceKind::LocalDesktop => "local_desktop",
        LoginSurfaceKind::RemoteView => "remote_view",
    };

    Ok(Json(LoginSurfaceResponse {
        request_id: login_id,
        kind: kind.to_string(),
        handle: surface.handle,
    }))
}

/// Normalize a free-form login provider string to a canonical key.
fn canonical_provider(provider: &str) -> &'static str {
    match provider.trim().to_ascii_lowercase().as_str() {
        "chatgpt" | "openai" | "codex" => "chatgpt",
        "claude" | "anthropic" => "claude",
        "gemini" | "google" => "gemini",
        "cursor" => "cursor",
        "grok" | "xai" => "grok",
        // Coding-plan providers (specs/Account-Onboarding.md §"Provider
        // catalog"); `moonshotai` and `zai-coding-plan` are models.dev ids.
        //
        // Moonshot's two products are two providers: `kimi` is the Kimi Code
        // membership (keys from the Kimi Code console, used against
        // `api.kimi.ai/coding`) and `kimi-platform` is the pay-as-you-go
        // Kimi API Platform (keys from `platform.moonshot.ai`). `moonshot`
        // and the models.dev id `moonshotai` name the platform, which is
        // what they have always meant here.
        "kimi" | "kimi-code" | "kimicode" => "kimi",
        "kimi-platform" | "moonshot" | "moonshotai" | "kimi-api" => "kimi-platform",
        "zai" | "z.ai" | "glm" | "zai-coding-plan" => "zai",
        "minimax" => "minimax",
        _ => "unknown",
    }
}

/// Per-provider login capabilities that drive the WebUI Add-account consent UX.
///
/// Pure (no I/O) so it is unit-testable and cheap. Source of the matrix is
/// `specs/Hard-Credential-Enrollment-and-Transfer.md` §1.2 (derived from the
/// Credential-Automation-Discovery D2 findings). Copy is intentionally editable
/// here as a catalog.
pub fn login_capabilities_for(provider: &str) -> LoginCapabilitiesResponse {
    let key = canonical_provider(provider);
    let bullets = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut caps = match key {
        "chatgpt" => LoginCapabilitiesResponse {
            provider: "chatgpt".into(),
            display_name: "ChatGPT".into(),
            benefits: bullets(&[
                "Deep Research",
                "Pro models",
                "Projects",
                "your plan's limits",
            ]),
            // TOTP is the confirmed unattended factor (Discovery D2). An
            // AH-managed soft-passkey is NOT offered yet: whether a provider
            // accepts a non-attested soft-passkey is an unconfirmed M15 open
            // question, so offering it would mislead (see the Claude case).
            keep_signed_in: KeepSignedInCapability {
                available: true,
                methods: vec![EnrollFactor::Totp],
                default: Some(EnrollFactor::Totp),
            },
            issued_token: IssuedTokenCapability {
                available: false,
                label: None,
                lifetime: None,
                recommended: false,
            },
            notice: None,
            default_autonomy: LoginAutonomy::StoredFactors,
            onboarding_methods: Vec::new(),
        },
        "claude" => LoginCapabilitiesResponse {
            provider: "claude".into(),
            display_name: "Claude".into(),
            benefits: bullets(&["Claude Max limits", "Projects", "Claude Code access"]),
            // Anthropic sign-in is passwordless email magic-link/code (Discovery
            // D2) — the email channel IS the factor. No passkey: it is not a
            // documented Anthropic login method and soft-passkey acceptance is
            // unconfirmed (M15), so it must not be offered here.
            keep_signed_in: KeepSignedInCapability {
                available: true,
                methods: vec![EnrollFactor::EmailChannel],
                default: Some(EnrollFactor::EmailChannel),
            },
            issued_token: IssuedTokenCapability {
                available: true,
                label: Some("setup-token".into()),
                lifetime: Some("~1 year".into()),
                recommended: true,
            },
            notice: None,
            default_autonomy: LoginAutonomy::PlusEmail,
            onboarding_methods: Vec::new(),
        },
        "cursor" => LoginCapabilitiesResponse {
            provider: "cursor".into(),
            display_name: "Cursor".into(),
            benefits: bullets(&["Cursor Pro model pool"]),
            keep_signed_in: KeepSignedInCapability {
                available: true,
                methods: vec![EnrollFactor::Totp],
                default: Some(EnrollFactor::Totp),
            },
            issued_token: IssuedTokenCapability {
                available: true,
                label: Some("API key".into()),
                lifetime: Some("long-lived".into()),
                recommended: false,
            },
            notice: None,
            default_autonomy: LoginAutonomy::StoredFactors,
            onboarding_methods: Vec::new(),
        },
        "grok" => LoginCapabilitiesResponse {
            provider: "grok".into(),
            display_name: "Grok".into(),
            benefits: bullets(&["SuperGrok models", "DeepSearch"]),
            keep_signed_in: KeepSignedInCapability {
                available: true,
                methods: vec![EnrollFactor::Totp],
                default: Some(EnrollFactor::Totp),
            },
            issued_token: IssuedTokenCapability {
                available: false,
                label: None,
                lifetime: None,
                recommended: false,
            },
            notice: None,
            default_autonomy: LoginAutonomy::StoredFactors,
            onboarding_methods: Vec::new(),
        },
        "gemini" => LoginCapabilitiesResponse {
            provider: "gemini".into(),
            display_name: "Gemini".into(),
            benefits: bullets(&["Gemini Advanced", "Deep Research"]),
            keep_signed_in: KeepSignedInCapability {
                available: false,
                methods: vec![],
                default: None,
            },
            issued_token: IssuedTokenCapability {
                available: false,
                label: None,
                lifetime: None,
                recommended: false,
            },
            notice: Some(
                "Google requires you to approve sign-ins yourself. Agent Harbor will notify you \
                 when it needs a quick sign-in; it can't keep this account signed in unattended."
                    .into(),
            ),
            default_autonomy: LoginAutonomy::HumanAlways,
            onboarding_methods: Vec::new(),
        },
        // Coding plans are key-first (specs/Subscription-Model.md §"Coding-plan
        // providers"): the account was created through a Google sign-in this
        // product never automates, so there is no sign-in grant to offer.
        "kimi" | "kimi-platform" | "zai" | "minimax" => LoginCapabilitiesResponse {
            provider: key.into(),
            display_name: match key {
                "kimi" => "Kimi Code",
                "kimi-platform" => "Kimi API Platform",
                "zai" => "Z.ai GLM",
                _ => "MiniMax",
            }
            .into(),
            benefits: bullets(&[match key {
                "kimi" => "Kimi Code membership",
                "kimi-platform" => "Kimi API pay-as-you-go",
                "zai" => "GLM Coding Plan",
                _ => "MiniMax Token Plan",
            }]),
            keep_signed_in: KeepSignedInCapability {
                available: false,
                methods: vec![],
                default: None,
            },
            issued_token: IssuedTokenCapability {
                available: false,
                label: None,
                lifetime: None,
                recommended: false,
            },
            notice: Some(
                "Add this plan with an API key from its dashboard. Agent Harbor never automates \
                 the sign-in you used to create the account."
                    .into(),
            ),
            default_autonomy: LoginAutonomy::HumanAlways,
            onboarding_methods: Vec::new(),
        },
        _ => LoginCapabilitiesResponse {
            provider: provider.to_string(),
            display_name: provider.to_string(),
            benefits: vec![],
            keep_signed_in: KeepSignedInCapability {
                available: false,
                methods: vec![],
                default: None,
            },
            issued_token: IssuedTokenCapability {
                available: false,
                label: None,
                lifetime: None,
                recommended: false,
            },
            notice: Some(
                "Unattended sign-in isn't configured for this provider yet; re-login will ask you."
                    .into(),
            ),
            default_autonomy: LoginAutonomy::HumanAlways,
            onboarding_methods: Vec::new(),
        },
    };
    caps.onboarding_methods = onboarding::onboarding_methods_for(key);
    caps
}

/// The providers the Add-account picker lists, in display order: every
/// canonical key `login_capabilities_for` serves a method for
/// (specs/Account-Onboarding.md §"Provider catalog").
pub const CATALOG_PROVIDERS: &[&str] = &[
    "claude",
    "chatgpt",
    "gemini",
    "cursor",
    "grok",
    "kimi",
    "kimi-platform",
    "zai",
    "minimax",
];

/// The provider listing (`GET /api/v1/login-capabilities`), from the same
/// descriptors the per-provider route serves.
pub fn login_providers() -> ah_rest_api_contract::LoginProvidersResponse {
    ah_rest_api_contract::LoginProvidersResponse {
        providers: CATALOG_PROVIDERS
            .iter()
            .map(|provider| {
                let caps = login_capabilities_for(provider);
                ah_rest_api_contract::LoginProviderSummary {
                    preferred_method: caps.onboarding_method(None).map(|method| method.kind),
                    provider: caps.provider,
                    display_name: caps.display_name,
                }
            })
            .collect(),
    }
}

/// GET /api/v1/login-capabilities
///
/// Every provider an account can be added for, so the WebUI picker is data,
/// not a hard-coded list (OB6). Pure/read-only; no tenant state.
pub async fn get_login_providers()
-> ServerResult<Json<ah_rest_api_contract::LoginProvidersResponse>> {
    Ok(Json(login_providers()))
}

/// GET /api/v1/login-capabilities/{provider}
///
/// Returns the per-provider consent descriptor the WebUI Add-account flow renders
/// its benefit headline + grant checkboxes from. Pure/read-only; no tenant state.
pub async fn get_login_capabilities(
    Path(provider): Path<String>,
) -> ServerResult<Json<LoginCapabilitiesResponse>> {
    Ok(Json(login_capabilities_for(&provider)))
}

#[cfg(test)]
mod login_capabilities_tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn claude_recommends_setup_token_and_email_channel() {
        let caps = login_capabilities_for("claude");
        assert!(caps.issued_token.available);
        assert!(caps.issued_token.recommended);
        assert_eq!(
            caps.keep_signed_in.default,
            Some(EnrollFactor::EmailChannel)
        );
        assert_eq!(caps.default_autonomy, LoginAutonomy::PlusEmail);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn chatgpt_offers_totp_not_passkey() {
        // Passkey is withheld until per-provider soft-passkey acceptance is
        // confirmed (M15); TOTP is the confirmed unattended factor (Discovery D2).
        let caps = login_capabilities_for("chatgpt");
        assert!(caps.keep_signed_in.available);
        assert_eq!(caps.keep_signed_in.methods, vec![EnrollFactor::Totp]);
        assert!(!caps.keep_signed_in.methods.contains(&EnrollFactor::Passkey));
        assert!(!caps.issued_token.available);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_provider_offers_passkey_until_confirmed() {
        for p in ["chatgpt", "claude", "cursor", "grok", "gemini"] {
            let caps = login_capabilities_for(p);
            assert!(
                !caps.keep_signed_in.methods.contains(&EnrollFactor::Passkey),
                "provider {p} must not offer an unconfirmed soft-passkey"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_is_escalation_first_with_a_notice() {
        let caps = login_capabilities_for("gemini");
        assert!(!caps.keep_signed_in.available);
        assert!(caps.notice.is_some());
        assert_eq!(caps.default_autonomy, LoginAutonomy::HumanAlways);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn provider_aliases_normalize() {
        assert_eq!(login_capabilities_for("openai").provider, "chatgpt");
        assert_eq!(login_capabilities_for("anthropic").provider, "claude");
        assert_eq!(login_capabilities_for("google").provider, "gemini");
        assert_eq!(login_capabilities_for("xai").provider, "grok");
        // `moonshot` and the models.dev `moonshotai` name the pay-as-you-go
        // platform; `kimi` is the Kimi Code membership.
        assert_eq!(
            login_capabilities_for("moonshotai").provider,
            "kimi-platform"
        );
        assert_eq!(login_capabilities_for("Moonshot").provider, "kimi-platform");
        assert_eq!(login_capabilities_for("kimi").provider, "kimi");
        assert_eq!(login_capabilities_for("kimi-code").provider, "kimi");
        assert_eq!(login_capabilities_for("glm").provider, "zai");
        assert_eq!(login_capabilities_for("zai-coding-plan").provider, "zai");
        assert_eq!(login_capabilities_for("MiniMax").provider, "minimax");
    }

    /// specs/Account-Onboarding.md OB1: every catalogued provider's descriptor
    /// carries its onboarding methods; the coding plans offer no sign-in grant
    /// and say why.
    #[test]
    #[serial_test::parallel(env)]
    fn descriptors_carry_onboarding_methods() {
        for p in [
            "chatgpt",
            "claude",
            "cursor",
            "grok",
            "gemini",
            "kimi",
            "kimi-platform",
            "zai",
            "minimax",
        ] {
            assert!(
                !login_capabilities_for(p).onboarding_methods.is_empty(),
                "{p} descriptor has no onboarding methods"
            );
        }
        for p in ["kimi", "kimi-platform", "zai", "minimax"] {
            let caps = login_capabilities_for(p);
            assert!(!caps.keep_signed_in.available);
            assert!(caps.notice.is_some());
            assert_eq!(caps.default_autonomy, LoginAutonomy::HumanAlways);
        }
    }

    /// OB6: the listing names every catalogued provider once, canonically,
    /// each with the preferred method its descriptor serves.
    #[test]
    #[serial_test::parallel(env)]
    fn the_provider_listing_is_the_catalog() {
        let listing = login_providers();
        let keys: Vec<&str> = listing.providers.iter().map(|p| p.provider.as_str()).collect();
        assert_eq!(keys, CATALOG_PROVIDERS);
        for provider in &listing.providers {
            assert_eq!(canonical_provider(&provider.provider), provider.provider);
            assert!(provider.preferred_method.is_some(), "{}", provider.provider);
        }
        let minimax = listing.providers.iter().find(|p| p.provider == "minimax").expect("listed");
        assert_eq!(minimax.display_name, "MiniMax");
        assert_eq!(
            minimax.preferred_method,
            Some(ah_rest_api_contract::OnboardingMethodKind::ApiKey)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unknown_provider_is_human_always() {
        let caps = login_capabilities_for("some-new-service");
        assert!(!caps.keep_signed_in.available);
        assert!(caps.onboarding_methods.is_empty());
        assert_eq!(caps.default_autonomy, LoginAutonomy::HumanAlways);
    }
}

/// Transition a login request into a terminal state (complete / withdraw /
/// expire).
///
/// POST /api/v1/login-requests/{id}/transition
///
/// Enforces the status-transition guard in the store: only a `Pending` request
/// may transition, and only into a terminal state; a request already in a
/// terminal state is rejected with a `400 Bad Request`.
pub async fn transition_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
    Json(request): Json<TransitionLoginRequest>,
) -> ServerResult<Json<TransitionLoginResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let existing = store
        .get_login(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    if existing.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot transition login request in '{}' status",
            existing.status
        )));
    }

    let target = contract_to_db_status(&request.status);
    if matches!(target, DbLoginStatus::Pending) {
        return Err(ServerError::BadRequest(
            "Login request transition target must be a terminal state".to_string(),
        ));
    }

    // The store guards the transition again (only Pending → terminal); a
    // rejection surfaces as a 400.
    let record = store
        .transition(id, target)
        .await
        .map_err(|e| ServerError::BadRequest(e.to_string()))?;

    // Interactive-Login-Requests M4 (normative decision 6): a completion fires
    // the resume seam. A `Completed` transition delivers a synthetic
    // authenticated message through `Session::deliver`, resuming a task-backed
    // session parked on `SessionEvent::LoginRequired` so it retries the provider
    // call — mirroring `respond_to_feedback`. A task-less requester instead
    // unblocks by long-polling this record's status (the M1 gateway wait), so it
    // needs no delivery. `Withdrawn` / `Expired` do not resume: the requester
    // observes them as a clean failure.
    //
    // Credential-Automation M17: a completed login whose request recorded a
    // hard-credential enrollment intent keeps that intent for the enrollment
    // drivers. They run on the host that holds the account's Agent Browser
    // Profile and fleet vault — `ah credentials enroll --request <id>` — in
    // a window the developer sees, not inside this handler: the server holds
    // neither the vault passphrase nor a display the developer watches
    // (`specs/Hard-Credential-Enrollment-and-Transfer.md` § 1.5.1). The
    // response names the command; it never carries a credential.
    let mut enrollment_pending = false;
    if matches!(record.status, DbLoginStatus::Completed) {
        enrollment_pending = load_enrollment_intent(&record.id.0.to_string()).is_some();
        if enrollment_pending {
            tracing::info!(
                request_id = %login_id,
                "login completed; hard-credential enrollment awaits `ah credentials enroll`"
            );
        }
        // A login request credential rotation raised to renew an expired
        // login resumes its session with rotation's continuation prompt
        // instead (`specs/Session-Activity-States.md` § An expired login).
        match state.inbox.take_rotation_login(&record.id.0.to_string()) {
            Some((session_id, item_id)) => {
                crate::login_rotation::resume_after_login(
                    &state,
                    &session_id,
                    &item_id,
                    &record.provider,
                )
                .await;
            }
            None => deliver_login_completion_to_session(&state, &record).await,
        }
    }

    // Immediate reap on any terminal transition (Login-Surface-Lifecycle): the
    // surface is a resource owned by the request, so completing/withdrawing/
    // expiring it reaps the login-session + its Chromium/Sway right away rather
    // than leaking them (the prior withdraw-leak). Spawned so the SIGKILL
    // backstop delay never blocks the transition response. Best-effort.
    {
        let reap_id = login_id.clone();
        tokio::spawn(async move { reap_login_surface(&reap_id).await });
    }

    Ok(Json(TransitionLoginResponse {
        id: record.id.0.to_string(),
        status: db_to_contract_status(&record.status),
        message: Some(if enrollment_pending {
            format!(
                "Login request transitioned to {}; to establish the requested hard credentials, \
                 run `ah credentials enroll --request {}` where the account's browser profile \
                 and vault live",
                record.status, record.id.0
            )
        } else {
            format!("Login request transitioned to {}", record.status)
        }),
    }))
}

#[cfg(test)]
mod auto_provision_tests {
    use super::build_login_session_args;

    /// The raise → provision contract (Credential-Automation M6): a Pending
    /// login request maps to the exact `ah desktop login-session` invocation that
    /// stands up the request-scoped `/novnc/{id}/` RemoteView — keyed by the
    /// request id and scoped to the request's authenticated `--owner` (the tenant
    /// the `/novnc/` proxy later enforces), driving a real Chromium.
    #[test]
    fn approval_surface_args_open_the_prepared_page_as_an_approval_surface() {
        let args = super::build_approval_surface_args(
            "4711",
            "owner-1",
            "https://shop.example.test/checkout",
            "real-chromium",
            std::path::Path::new("/run/user/1000/ah-approval-surfaces/4711/vnc.sock"),
            std::path::Path::new("/run/user/1000/ah-approval-surfaces/4711/novnc.sock"),
        );
        let value_of = |flag: &str| {
            let at = args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("no {flag}"));
            args[at + 1].clone()
        };
        assert_eq!(&args[..2], ["desktop", "login-session"]);
        assert_eq!(value_of("--request-id"), "4711");
        assert_eq!(value_of("--owner"), "owner-1");
        assert_eq!(value_of("--url"), "https://shop.example.test/checkout");
        // APR-AREQ6: the VNC server and the noVNC bridge listen on the
        // request's private sockets, never on a loopback TCP port.
        assert_eq!(
            value_of("--novnc"),
            "unix:/run/user/1000/ah-approval-surfaces/4711/novnc.sock"
        );
        assert_eq!(
            value_of("--vnc"),
            "unix:/run/user/1000/ah-approval-surfaces/4711/vnc.sock"
        );
        assert!(args.contains(&"--approval-surface".to_string()));
        // The browser is driven over the daemon's debugging pipe (APR-AREQ6).
        assert!(args.contains(&"--cdp-pipe".to_string()));
        assert!(
            !args.iter().any(|a| a.contains("remote-debugging-port")),
            "{args:?}"
        );
        // A URL surface names no login provider.
        assert!(!args.contains(&"--service".to_string()), "{args:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn login_session_args_are_keyed_by_request_id_owner_and_provider() {
        let args = build_login_session_args(
            "42",
            "org-abc",
            "chatgpt",
            "real-chromium",
            "127.0.0.1:7013",
        );
        assert_eq!(
            args,
            vec![
                "desktop",
                "login-session",
                "--request-id",
                "42",
                "--owner",
                "org-abc",
                "--service",
                "chatgpt",
                "--browser",
                "real-chromium",
                "--novnc",
                "127.0.0.1:7013",
            ]
        );
        // The request id keys the /novnc/{id}/ proxy scope, the owner is the
        // proxy's caller check, and the engine is a real (non-Electron) Chromium.
        let rid = args.iter().position(|a| a == "--request-id").map(|i| &args[i + 1]);
        assert_eq!(rid.map(String::as_str), Some("42"));
        let owner = args.iter().position(|a| a == "--owner").map(|i| &args[i + 1]);
        assert_eq!(owner.map(String::as_str), Some("org-abc"));
        assert!(args.iter().any(|a| a == "real-chromium"));
        // Each request gets its own loopback noVNC bind (not the shared 6080).
        let novnc = args.iter().position(|a| a == "--novnc").map(|i| &args[i + 1]);
        assert_eq!(novnc.map(String::as_str), Some("127.0.0.1:7013"));
    }
}

/// Login-Surface-Lifecycle teardown on Windows: the login-session is owned
/// through a kill-on-close Job Object (`surface_process`), so reaping must stop
/// the launcher *and* everything it started — the counterpart of the Unix
/// process-group `SIGKILL`. These drive the production seams
/// ([`start_login_surface`], [`run_login_surface_reap_sweep`],
/// [`login_session_alive`]) with a stand-in two-level tree in place of
/// `ah desktop login-session` (which is Linux-only).
#[cfg(all(test, windows))]
mod surface_teardown_tests {
    use super::{
        login_session_alive, run_login_surface_reap_sweep, start_login_surface,
        surface_sidecar_path,
    };
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Generous bound for process start/exit on a loaded host; reaching it is a
    /// failure, never a wait the passing path sits through.
    const PROCESS_DEADLINE: Duration = Duration::from_secs(60);

    /// Sets an environment variable for the test's lifetime. nextest runs each
    /// test in its own process, so this cannot race another test.
    struct EnvGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(name);
            unsafe { std::env::set_var(name, value) };
            Self { name, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(self.name, value),
                    None => std::env::remove_var(self.name),
                }
            }
        }
    }

    fn cmd_exe() -> std::ffi::OsString {
        std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into())
    }

    /// `ping.exe` by absolute path: the dev environment's `PATH` need not
    /// include System32, and a bare `ping` would then never start.
    fn ping_exe() -> std::path::PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        std::path::Path::new(&root).join("System32").join("PING.EXE")
    }

    enum TreeOutput {
        /// The grandchild produced its first output: the whole tree is up.
        Started,
        /// Every holder of the pipe's write end has exited.
        Closed,
    }

    /// Launch, through the production seam, `cmd.exe` running a long-lived
    /// `ping` grandchild — the shape of login-session → Chromium/Sway. Both
    /// inherit the same pipe as stdout, so the read end reaches end-of-file only
    /// once *every* process of the tree has exited: an oracle for "the whole
    /// tree is gone" that needs no PID bookkeeping.
    fn start_tree(request_id: &str) -> mpsc::Receiver<TreeOutput> {
        let (mut reader, writer) = std::io::pipe().expect("create pipe");
        let ping = ping_exe();
        assert!(ping.is_file(), "missing {}", ping.display());
        let mut command = std::process::Command::new(cmd_exe());
        // `cmd /c` echoes nothing itself, so the first byte comes from ping.
        // `raw_arg`: cmd.exe parses its own command line and does not
        // understand the `\"` escaping `arg` would apply to embedded quotes
        // (https://learn.microsoft.com/windows-server/administration/windows-commands/cmd).
        command
            .args(["/d", "/c"])
            .raw_arg(format!("\"{}\" -n 3600 127.0.0.1", ping.display()))
            .stdin(std::process::Stdio::null())
            .stdout(writer);
        // `command` (and with it our copy of the write end) is consumed here.
        start_login_surface(request_id, command).expect("start login surface tree");

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut first = [0u8; 1];
            if matches!(reader.read(&mut first), Ok(n) if n > 0) {
                let _ = tx.send(TreeOutput::Started);
            }
            let mut rest = Vec::new();
            let _ = reader.read_to_end(&mut rest);
            let _ = tx.send(TreeOutput::Closed);
        });
        rx
    }

    fn expect(rx: &mpsc::Receiver<TreeOutput>, what: &str) -> TreeOutput {
        rx.recv_timeout(PROCESS_DEADLINE)
            .unwrap_or_else(|err| panic!("{what}: no event within {PROCESS_DEADLINE:?} ({err})"))
    }

    #[tokio::test]
    #[serial_test::serial(env, login_surface_registry)]
    async fn idle_reap_terminates_the_whole_login_session_tree() {
        let _env = crate::test_env::EnvSnapshot::take();
        let registry = tempfile::tempdir().expect("registry dir");
        let _registry = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path());
        // A 1 ms grace makes the spawn-time heartbeat stale almost at once.
        let _grace = EnvGuard::set("AH_LOGIN_SURFACE_IDLE_GRACE_MS", "1");
        let id = "9100001";

        let rx = start_tree(id);
        assert!(
            matches!(expect(&rx, "tree start"), TreeOutput::Started),
            "the stand-in tree exited before producing output"
        );
        assert!(
            login_session_alive(id),
            "a running login-session must read as alive"
        );
        let pid_sidecar = surface_sidecar_path("pid", id).expect("pid sidecar path");
        let heartbeat_sidecar = surface_sidecar_path("heartbeat", id).expect("heartbeat path");
        assert!(
            pid_sidecar.is_file(),
            "start must record the login-session PID"
        );
        assert!(
            heartbeat_sidecar.is_file(),
            "start must stamp the initial heartbeat"
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        let reaped = run_login_surface_reap_sweep().await;
        assert_eq!(
            reaped,
            vec![id.to_string()],
            "the stale surface must be reaped"
        );

        // End-of-file proves cmd.exe AND its ping grandchild are gone; killing
        // only the recorded root PID would leave ping holding the pipe open.
        assert!(
            matches!(expect(&rx, "tree teardown"), TreeOutput::Closed),
            "unexpected tree event after reap"
        );
        assert!(
            !login_session_alive(id),
            "a reaped login-session must read as not alive"
        );
        assert!(!pid_sidecar.exists(), "reap must clear the PID sidecar");
        assert!(
            !heartbeat_sidecar.exists(),
            "reap must clear the heartbeat sidecar"
        );

        // Idempotent: a second sweep finds nothing and reaping again is a no-op.
        assert!(run_login_surface_reap_sweep().await.is_empty());
        super::reap_login_surface(id).await;
    }

    #[tokio::test]
    #[serial_test::serial(env, login_surface_registry)]
    async fn exited_login_session_reads_as_not_alive_so_heartbeat_respawns_it() {
        let _env = crate::test_env::EnvSnapshot::take();
        let registry = tempfile::tempdir().expect("registry dir");
        let _registry = EnvGuard::set("AH_LOGIN_SURFACE_REGISTRY_DIR", registry.path());
        let id = "9100002";
        assert!(
            !login_session_alive(id),
            "an unknown request has no live login-session"
        );

        let mut command = std::process::Command::new(cmd_exe());
        command
            .args(["/d", "/c", "exit 0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        start_login_surface(id, command).expect("start short-lived login surface");

        let deadline = std::time::Instant::now() + PROCESS_DEADLINE;
        while login_session_alive(id) {
            assert!(
                std::time::Instant::now() < deadline,
                "an exited login-session still reads as alive after {PROCESS_DEADLINE:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        super::reap_login_surface(id).await;
        assert!(!login_session_alive(id));
    }
}

#[cfg(test)]
mod login_session_environment_tests {
    #[test]
    fn the_login_session_inherits_no_server_secret() {
        let command = super::login_session_command(std::path::Path::new("ah"), &[]);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_os_string())
            .collect();
        for name in ah_core::server_secrets::SERVER_SECRET_ENV_VARS {
            assert!(removed.iter().any(|listed| listed == name), "{name}");
        }
    }
}
