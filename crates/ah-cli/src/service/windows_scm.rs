// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12 — Windows Service Control Manager back-end.
//!
//! Two halves live here:
//!
//! * The **control** half ([`enable`], [`disable`], [`status`],
//!   [`restart`], [`start_existing_service`]) drives the SCM from an
//!   ordinary console process. `ah enroll daemon *` and
//!   [`crate::server::service_activator::WindowsScmActivator`] both go
//!   through it.
//! * The **service** half ([`run_service_dispatcher`]) is what the SCM
//!   itself executes. A Windows service is *not* a console process: it
//!   must hand its main thread to `StartServiceCtrlDispatcherW`,
//!   register a control handler, and report
//!   `START_PENDING` → `RUNNING` → `STOP_PENDING` → `STOPPED` with
//!   monotonically increasing checkpoints. Critically, an SCM stop
//!   request arrives *through that handler*, not as a console control
//!   event, so `ShutdownSignals` in `daemon::runtime` never sees it —
//!   the handler therefore pokes the enrollment daemon's existing
//!   graceful-drain `Notify` rather than duplicating the drain.
//!
//! ## Why `windows-sys` and not the `windows-service` crate
//!
//! `windows-sys` is already a `[target.'cfg(windows)'.dependencies]`
//! entry of this crate and of `ah-daemon` (see `ah-daemon/src/spawn.rs`
//! and `pidfile.rs`), so the SCM surface costs exactly one added
//! feature flag (`Win32_System_Services`) and zero new crates in
//! `Cargo.lock`. `windows-service` would add a third-party wrapper plus
//! its own `windows-sys` pin for an API surface that is a dozen
//! `advapi32` calls. The wrapper's main value — a safe `ServiceStatus`
//! builder and a `define_windows_service!` macro — is ~150 lines we
//! need anyway to bridge into `tokio` and into the daemon's existing
//! `Notify`-based drain.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE, ERROR_SERVICE_NOT_ACTIVE,
    GetLastError, NO_ERROR,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    RegisterServiceCtrlHandlerExW, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW, StartServiceW,
};

use super::{ServiceSpec, ServiceState};
use crate::server::enrollment_agent::EnrollmentAgentArgs;

/// How long `enable` / `restart` wait for the SCM to move the service
/// out of `START_PENDING`, and `disable` / `restart` wait for
/// `STOP_PENDING` to reach `STOPPED`.
const TRANSITION_TIMEOUT: Duration = Duration::from_secs(30);

/// Poll interval while waiting for a state transition.
const TRANSITION_POLL: Duration = Duration::from_millis(100);

/// `dwWaitHint` we advertise for `START_PENDING` / `STOP_PENDING`, in
/// milliseconds. The SCM uses it to decide how long to tolerate a
/// pending state before declaring the service hung.
const PENDING_WAIT_HINT_MS: u32 = 20_000;

// ---------------------------------------------------------------------
// UTF-16 helpers
// ---------------------------------------------------------------------

/// NUL-terminated UTF-16 for a `PCWSTR` argument.
fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn last_error() -> u32 {
    // SAFETY: `GetLastError` reads this thread's last-error slot; it
    // takes no arguments and cannot fail.
    unsafe { GetLastError() }
}

/// Format a Win32 error code with the extra context an operator needs
/// most often: that service registration requires elevation.
fn win32_err(op: &str, code: u32) -> anyhow::Error {
    let io = std::io::Error::from_raw_os_error(code as i32);
    if code == ERROR_ACCESS_DENIED {
        anyhow::anyhow!(
            "{op} failed: {io} (os error {code}). Registering or removing a Windows \
             service requires Administrator rights — re-run this command from an \
             elevated shell."
        )
    } else {
        anyhow::anyhow!("{op} failed: {io} (os error {code})")
    }
}

// ---------------------------------------------------------------------
// RAII handle wrappers
// ---------------------------------------------------------------------

/// Owned `SC_HANDLE`. Closes on drop so no code path leaks a handle —
/// which matters for removal in particular: the SCM only deletes the
/// `HKLM\SYSTEM\CurrentControlSet\Services\<name>` key once the last
/// handle to a `DeleteService`d service is closed.
struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a live SC_HANDLE obtained from
            // OpenSCManagerW / OpenServiceW / CreateServiceW and not
            // closed anywhere else (the field is private and never
            // copied out).
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
}

// SAFETY: an SC_HANDLE is a kernel handle, valid process-wide and
// usable from any thread; the SCM APIs that consume it are themselves
// thread-safe. The wrapper owns the handle exclusively.
unsafe impl Send for ScHandle {}
unsafe impl Sync for ScHandle {}

impl ScHandle {
    fn raw(&self) -> SC_HANDLE {
        self.0
    }
}

/// Open the SCM database. `write` selects between the read-only
/// `SC_MANAGER_CONNECT` (enough for open/query/start/stop) and
/// `SC_MANAGER_ALL_ACCESS` (needed to create a service).
fn open_scm(write: bool) -> Result<ScHandle> {
    let access = if write {
        SC_MANAGER_ALL_ACCESS
    } else {
        SC_MANAGER_CONNECT
    };
    // SAFETY: both machine-name and database-name are optional and
    // NULL selects "this machine" / "ServicesActive"; `access` is a
    // valid access mask. Failure is signalled by a NULL return, which
    // we check.
    let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), access) };
    if h.is_null() {
        return Err(win32_err("OpenSCManagerW", last_error()));
    }
    Ok(ScHandle(h))
}

/// Open a service by name. Returns `Ok(None)` when the service is not
/// registered — the caller distinguishes "absent" from "cannot open".
fn open_service(scm: &ScHandle, name: &str, access: u32) -> Result<Option<ScHandle>> {
    let wname = wide(name);
    // SAFETY: `scm.raw()` is a live SCM handle, `wname` is a
    // NUL-terminated UTF-16 buffer that outlives the call, and `access`
    // is a valid access mask. NULL return means failure; we inspect
    // GetLastError to tell "does not exist" from a real error.
    let h = unsafe { OpenServiceW(scm.raw(), wname.as_ptr(), access) };
    if h.is_null() {
        let code = last_error();
        if code == ERROR_SERVICE_DOES_NOT_EXIST {
            return Ok(None);
        }
        return Err(win32_err(&format!("OpenServiceW('{name}')"), code));
    }
    Ok(Some(ScHandle(h)))
}

/// Read the live `SERVICE_STATUS_PROCESS` for an open service handle.
fn query_status(svc: &ScHandle) -> Result<SERVICE_STATUS_PROCESS> {
    let mut buf = SERVICE_STATUS_PROCESS::default();
    let mut needed: u32 = 0;
    let size = std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32;
    // SAFETY: `buf` is a correctly sized, correctly aligned
    // SERVICE_STATUS_PROCESS; `size` is its exact byte length; `needed`
    // is a live u32 the API writes on buffer-too-small (which cannot
    // happen here since SC_STATUS_PROCESS_INFO returns exactly this
    // struct).
    let ok = unsafe {
        QueryServiceStatusEx(
            svc.raw(),
            SC_STATUS_PROCESS_INFO,
            (&raw mut buf).cast::<u8>(),
            size,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(win32_err("QueryServiceStatusEx", last_error()));
    }
    Ok(buf)
}

/// Project the SCM's `dwCurrentState` onto the cross-platform
/// [`ServiceState`].
fn map_state(raw: u32) -> ServiceState {
    match raw {
        s if s == SERVICE_RUNNING => ServiceState::Running,
        s if s == SERVICE_START_PENDING => ServiceState::StartPending,
        s if s == SERVICE_STOP_PENDING => ServiceState::StopPending,
        s if s == SERVICE_STOPPED => ServiceState::Stopped,
        other => ServiceState::Other(format!("scm-state-{other}")),
    }
}

// ---------------------------------------------------------------------
// Control half — install / remove / start / stop / query
// ---------------------------------------------------------------------

/// True when this process can open the SCM for write, i.e. when it has
/// the Administrator rights service registration needs.
///
/// Probing `OpenSCManagerW(SC_MANAGER_ALL_ACCESS)` is a more honest
/// answer than a token-group check: it is exactly the call that will
/// fail later, so a `true` here means `enable` really can proceed.
pub fn has_service_control_rights() -> bool {
    open_scm(true).is_ok()
}

/// Register the service if absent, reconcile its configuration if
/// present, then ensure it is running.
pub fn enable(spec: &ServiceSpec) -> Result<()> {
    let scm = open_scm(true)?;
    let image_path = spec.command_line();
    let wname = wide(&spec.name);
    let wdisplay = wide(&spec.display_name);
    let wimage = wide(&image_path);

    let svc = match open_service(&scm, &spec.name, SERVICE_ALL_ACCESS)? {
        Some(existing) => {
            // Idempotent path: rewrite the config so an `ah` that moved
            // on disk (a fresh `cargo build`, an upgrade) does not leave
            // the SCM pointing at a stale ImagePath.
            //
            // SAFETY: `existing.raw()` is a live service handle opened
            // with SERVICE_CHANGE_CONFIG (part of SERVICE_ALL_ACCESS);
            // every wide string outlives the call; SERVICE_NO_CHANGE in
            // the error-control slot and NULL in the optional slots are
            // the documented "leave alone" values.
            let ok = unsafe {
                ChangeServiceConfigW(
                    existing.raw(),
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    wimage.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    wdisplay.as_ptr(),
                )
            };
            if ok == 0 {
                let code = last_error();
                if code == ERROR_SERVICE_MARKED_FOR_DELETE {
                    bail!(
                        "service '{}' is marked for deletion from a previous \
                         `ah enroll daemon disable`; close any open services.msc \
                         window (it holds a handle) and retry",
                        spec.name
                    );
                }
                return Err(win32_err(
                    &format!("ChangeServiceConfigW('{}')", spec.name),
                    code,
                ));
            }
            info!(
                component = "ah-service",
                service = %spec.name,
                image_path = %image_path,
                "reconciled existing Windows service registration"
            );
            existing
        }
        None => {
            // SAFETY: `scm.raw()` was opened with SC_MANAGER_ALL_ACCESS
            // (which includes SC_MANAGER_CREATE_SERVICE); all wide
            // strings outlive the call; NULL is the documented value
            // for every optional argument (load-order group, tag id,
            // dependencies, account name — NULL means LocalSystem —
            // and password).
            let h = unsafe {
                CreateServiceW(
                    scm.raw(),
                    wname.as_ptr(),
                    wdisplay.as_ptr(),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    wimage.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if h.is_null() {
                return Err(win32_err(
                    &format!("CreateServiceW('{}')", spec.name),
                    last_error(),
                ));
            }
            info!(
                component = "ah-service",
                service = %spec.name,
                image_path = %image_path,
                "registered Windows service"
            );
            ScHandle(h)
        }
    };

    set_description(&svc, &spec.description);
    start_service_handle(&svc, &spec.name)?;
    wait_for_state(&svc, |s| s == ServiceState::Running, "RUNNING")?;
    Ok(())
}

/// Best-effort `SERVICE_CONFIG_DESCRIPTION`. A failure here is cosmetic
/// (the description column in `services.msc`), so it warns rather than
/// aborting an otherwise-successful install.
fn set_description(svc: &ScHandle, description: &str) {
    let mut wdesc = wide(description);
    let mut info = SERVICE_DESCRIPTIONW {
        lpDescription: wdesc.as_mut_ptr(),
    };
    // SAFETY: `svc.raw()` is a live handle with SERVICE_CHANGE_CONFIG;
    // `info` matches the layout SERVICE_CONFIG_DESCRIPTION expects and
    // both it and the string it points at outlive the call.
    let ok = unsafe {
        ChangeServiceConfig2W(
            svc.raw(),
            SERVICE_CONFIG_DESCRIPTION,
            (&raw mut info).cast::<core::ffi::c_void>(),
        )
    };
    if ok == 0 {
        warn!(
            component = "ah-service",
            code = last_error(),
            "could not set the service description; continuing"
        );
    }
}

/// Issue `StartServiceW`, treating "already running" as success.
fn start_service_handle(svc: &ScHandle, name: &str) -> Result<()> {
    // SAFETY: `svc.raw()` is a live handle opened with SERVICE_START;
    // zero arguments with a NULL argv is the documented "no service
    // arguments" form.
    let ok = unsafe { StartServiceW(svc.raw(), 0, std::ptr::null()) };
    if ok == 0 {
        let code = last_error();
        if code == ERROR_SERVICE_ALREADY_RUNNING {
            return Ok(());
        }
        return Err(win32_err(&format!("StartServiceW('{name}')"), code));
    }
    Ok(())
}

/// Poll `QueryServiceStatusEx` until `pred` holds or
/// [`TRANSITION_TIMEOUT`] elapses.
fn wait_for_state(
    svc: &ScHandle,
    pred: impl Fn(ServiceState) -> bool,
    want: &str,
) -> Result<ServiceState> {
    let deadline = Instant::now() + TRANSITION_TIMEOUT;
    loop {
        let st = query_status(svc)?;
        let mapped = map_state(st.dwCurrentState);
        if pred(mapped.clone()) {
            return Ok(mapped);
        }
        if Instant::now() >= deadline {
            bail!(
                "timed out after {:?} waiting for the service to reach {want} \
                 (last reported state: {mapped}, win32 exit code {})",
                TRANSITION_TIMEOUT,
                st.dwWin32ExitCode
            );
        }
        std::thread::sleep(TRANSITION_POLL);
    }
}

/// Stop the service (if running) and delete its registration.
///
/// Removal leaves no residue: the service is driven to `STOPPED`
/// first, then `DeleteService` marks it deleted, and every handle is
/// dropped before returning so the SCM actually removes the
/// `HKLM\SYSTEM\CurrentControlSet\Services\<name>` key rather than
/// leaving it marked-for-delete.
pub fn disable(spec: &ServiceSpec) -> Result<()> {
    let scm = open_scm(true)?;
    let Some(svc) = open_service(&scm, &spec.name, SERVICE_ALL_ACCESS)? else {
        // Idempotent: disabling an absent service is a no-op success.
        info!(
            component = "ah-service",
            service = %spec.name,
            "service is not registered; nothing to remove"
        );
        return Ok(());
    };

    stop_service_handle(&svc, &spec.name)?;

    // SAFETY: `svc.raw()` is a live handle opened with DELETE (part of
    // SERVICE_ALL_ACCESS).
    let ok = unsafe { DeleteService(svc.raw()) };
    if ok == 0 {
        let code = last_error();
        if code != ERROR_SERVICE_MARKED_FOR_DELETE {
            return Err(win32_err(&format!("DeleteService('{}')", spec.name), code));
        }
    }

    // Drop both handles: `DeleteService` only *marks* the service
    // deleted, and the SCM defers the actual
    // `HKLM\SYSTEM\CurrentControlSet\Services\<name>` removal until the
    // last handle to it closes.
    drop(svc);
    drop(scm);

    // ...and then wait for the removal to actually land. Dropping our
    // own handles is necessary but not sufficient: the SCM holds a
    // short-lived reference of its own to a service it has just
    // stopped, during which the name still resolves and `status()`
    // reports `stopped` rather than `not-installed`. Returning before
    // that settles would make `disable` a lie — a following `enable`
    // would hit `ERROR_SERVICE_MARKED_FOR_DELETE`, and "removal leaves
    // no registry residue" would be true only eventually.
    wait_for_deletion(&spec.name)?;

    info!(
        component = "ah-service",
        service = %spec.name,
        "removed Windows service registration"
    );
    Ok(())
}

/// Poll until `name` no longer resolves in the SCM database, or
/// [`TRANSITION_TIMEOUT`] elapses.
fn wait_for_deletion(name: &str) -> Result<()> {
    let deadline = Instant::now() + TRANSITION_TIMEOUT;
    loop {
        // A fresh SCM handle each pass, dropped before the next check:
        // holding one open across the wait would itself keep a database
        // reference alive.
        let still_registered = {
            let scm = open_scm(false)?;
            open_service(&scm, name, SERVICE_QUERY_STATUS)?.is_some()
        };
        if !still_registered {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "service '{name}' is still registered {TRANSITION_TIMEOUT:?} after \
                 DeleteService; something else holds an open handle to it (a running \
                 services.msc window is the usual culprit)"
            );
        }
        std::thread::sleep(TRANSITION_POLL);
    }
}

/// Send `SERVICE_CONTROL_STOP` and wait for `STOPPED`. A service that
/// is already stopped is success.
fn stop_service_handle(svc: &ScHandle, name: &str) -> Result<()> {
    let current = map_state(query_status(svc)?.dwCurrentState);
    if current == ServiceState::Stopped {
        return Ok(());
    }
    if current != ServiceState::StopPending {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: `svc.raw()` is a live handle opened with
        // SERVICE_STOP; `status` is a live, correctly-typed out
        // parameter.
        let ok = unsafe { ControlService(svc.raw(), SERVICE_CONTROL_STOP, &raw mut status) };
        if ok == 0 {
            let code = last_error();
            if code != ERROR_SERVICE_NOT_ACTIVE {
                return Err(win32_err(&format!("ControlService(STOP, '{name}')"), code));
            }
            return Ok(());
        }
    }
    wait_for_state(svc, |s| s == ServiceState::Stopped, "STOPPED")?;
    Ok(())
}

/// Ask the SCM to stop a registered service and wait for `STOPPED`.
///
/// Distinct from [`disable`], which also removes the registration.
/// Exposed so an operator (and the M12 E2E) can stop the daemon without
/// unregistering it — the state the on-demand activator then wakes it
/// from.
pub fn stop(spec: &ServiceSpec) -> Result<()> {
    let scm = open_scm(false)?;
    let Some(svc) = open_service(&scm, &spec.name, SERVICE_QUERY_STATUS | SERVICE_STOP)? else {
        bail!("service '{}' is not registered", spec.name);
    };
    stop_service_handle(&svc, &spec.name)
}

/// Report the current [`ServiceState`], or
/// [`ServiceState::NotInstalled`] when the service is not registered.
pub fn status(spec: &ServiceSpec) -> Result<ServiceState> {
    let scm = open_scm(false)?;
    let Some(svc) = open_service(&scm, &spec.name, SERVICE_QUERY_STATUS)? else {
        return Ok(ServiceState::NotInstalled);
    };
    Ok(map_state(query_status(&svc)?.dwCurrentState))
}

/// Stop-then-start an already-registered service.
pub fn restart(spec: &ServiceSpec) -> Result<()> {
    let scm = open_scm(false)?;
    let Some(svc) = open_service(
        &scm,
        &spec.name,
        SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP,
    )?
    else {
        bail!(
            "service '{}' is not registered; run `ah enroll daemon enable` first",
            spec.name
        );
    };
    stop_service_handle(&svc, &spec.name)?;
    start_service_handle(&svc, &spec.name)?;
    wait_for_state(&svc, |s| s == ServiceState::Running, "RUNNING")?;
    Ok(())
}

/// Start an already-registered service without touching its
/// configuration. This is the [`crate::server::service_activator`]
/// entry point: it needs no elevation beyond `SERVICE_START` and must
/// not create anything.
///
/// Returns `Ok(false)` when no service by that name exists (the caller
/// falls back to a direct spawn), `Ok(true)` when the service is
/// running or a start was issued.
pub fn start_existing_service(name: &str) -> Result<bool> {
    let scm = open_scm(false)?;
    let Some(svc) = open_service(&scm, name, SERVICE_QUERY_STATUS | SERVICE_START)? else {
        return Ok(false);
    };
    if map_state(query_status(&svc)?.dwCurrentState).is_live() {
        return Ok(true);
    }
    start_service_handle(&svc, name)?;
    Ok(true)
}

// ---------------------------------------------------------------------
// Service half — the SCM service control dispatcher
// ---------------------------------------------------------------------

/// `SERVICE_STATUS_HANDLE` from `RegisterServiceCtrlHandlerExW`, stored
/// as a `usize` so it can live in an atomic.
///
/// A global is unavoidable: the SCM's `ServiceMain` signature takes no
/// context pointer, so `service_main` cannot receive the handle any
/// other way. Only `service_main` writes it, exactly once, before the
/// handler can be invoked.
static STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);

/// Monotonically increasing checkpoint reported with every pending
/// status, so the SCM can tell progress from a hang.
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);

/// The state the handler reports back for `SERVICE_CONTROL_INTERROGATE`.
static CURRENT_STATE: AtomicU32 = AtomicU32::new(0);

/// Args the SCM-launched process must run. Populated by
/// [`run_service_dispatcher`] before `StartServiceCtrlDispatcherW`, read
/// by `service_main` on the dispatcher's thread.
static SERVICE_ARGS: OnceLock<EnrollmentAgentArgs> = OnceLock::new();

/// Service name, needed by `service_main` for
/// `RegisterServiceCtrlHandlerExW`.
static SERVICE_NAME: OnceLock<String> = OnceLock::new();

/// The stop channel bridging the SCM control handler to the enrollment
/// daemon's own graceful-drain path.
///
/// `notify_one` (not `notify_waiters`) is deliberate: it stores a
/// permit when nobody is waiting yet, so a stop that arrives in the
/// window between `SERVICE_RUNNING` and the daemon's `select!` reaching
/// its await point is still honoured instead of being dropped.
static STOP_NOTIFY: OnceLock<std::sync::Arc<tokio::sync::Notify>> = OnceLock::new();

/// Result of the service body, handed back to [`run_service_dispatcher`]
/// after the dispatcher returns.
static SERVICE_RESULT: std::sync::Mutex<Option<Result<(), String>>> = std::sync::Mutex::new(None);

/// Report a `SERVICE_STATUS` to the SCM.
///
/// `accept_stop` is false for pending states because the SCM must not
/// queue a second control while a transition is in flight.
fn report_status(state: u32, wait_hint_ms: u32, exit_code: u32) {
    let raw = STATUS_HANDLE.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    CURRENT_STATE.store(state, Ordering::SeqCst);
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let checkpoint = if pending {
        CHECKPOINT.fetch_add(1, Ordering::SeqCst) + 1
    } else {
        CHECKPOINT.store(0, Ordering::SeqCst);
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: checkpoint,
        dwWaitHint: wait_hint_ms,
    };
    // SAFETY: `raw` is the SERVICE_STATUS_HANDLE returned by
    // RegisterServiceCtrlHandlerExW and stored exactly once by
    // `service_main`; `status` is a fully-initialized SERVICE_STATUS
    // that outlives the call.
    unsafe {
        SetServiceStatus(raw as SERVICE_STATUS_HANDLE, &raw const status);
    }
}

/// SCM control handler. Runs on an SCM-owned thread, so it must return
/// promptly — it reports `STOP_PENDING` and pokes the drain, then lets
/// `service_main` finish the teardown and report `STOPPED`.
///
/// # Safety
/// Called by the SCM with the signature `LPHANDLER_FUNCTION_EX`
/// prescribes. It dereferences none of its pointer arguments.
unsafe extern "system" fn service_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        // An SCM stop is *not* delivered as a console control event, so
        // `ShutdownSignals` in `daemon::runtime` never sees it. Route it
        // into the very same graceful drain a Ctrl-Break would trigger:
        // broadcast Goodbye, tear down the enrollment pool, unlink the
        // control + router sockets, remove the PID file.
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report_status(SERVICE_STOP_PENDING, PENDING_WAIT_HINT_MS, 0);
            if let Some(n) = STOP_NOTIFY.get() {
                n.notify_one();
            }
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => {
            report_status(CURRENT_STATE.load(Ordering::SeqCst), 0, 0);
            NO_ERROR
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// The SCM's `ServiceMain`. Registers the handler, drives the status
/// machine, and runs the enrollment daemon on a private tokio runtime.
///
/// # Safety
/// Called by the SCM with the signature `LPSERVICE_MAIN_FUNCTIONW`
/// prescribes. It dereferences none of its pointer arguments; the
/// service takes its configuration from [`SERVICE_ARGS`] instead of
/// from `argv`, because `ah`'s clap parse already happened in the
/// parent invocation.
unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    let name = SERVICE_NAME.get().map(String::as_str).unwrap_or_default();
    let wname = wide(name);
    // SAFETY: `wname` is a NUL-terminated UTF-16 buffer that outlives
    // the call; `service_handler` has the required signature; a NULL
    // context is fine because the handler uses process globals.
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(wname.as_ptr(), Some(service_handler), std::ptr::null())
    };
    if handle.is_null() {
        if let Ok(mut slot) = SERVICE_RESULT.lock() {
            *slot = Some(Err(format!(
                "RegisterServiceCtrlHandlerExW failed: os error {}",
                last_error()
            )));
        }
        return;
    }
    STATUS_HANDLE.store(handle as usize, Ordering::SeqCst);

    report_status(SERVICE_START_PENDING, PENDING_WAIT_HINT_MS, 0);

    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let _ = STOP_NOTIFY.set(stop.clone());

    let Some(args) = SERVICE_ARGS.get().cloned() else {
        report_status(SERVICE_STOPPED, 0, ERROR_CALL_NOT_IMPLEMENTED);
        return;
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(err) => {
            if let Ok(mut slot) = SERVICE_RESULT.lock() {
                *slot = Some(Err(format!("build service tokio runtime: {err}")));
            }
            report_status(SERVICE_STOPPED, 0, 1);
            return;
        }
    };
    // Second checkpoint: runtime built, sockets not yet bound.
    report_status(SERVICE_START_PENDING, PENDING_WAIT_HINT_MS, 0);

    // Only report RUNNING once the daemon has actually bound its
    // control + router sockets and started the enrollment pool —
    // reporting it before that would tell the SCM (and any client
    // blocked in `wait_for_state`) that the executor is reachable when
    // it is not.
    let on_ready = Box::new(|| {
        report_status(SERVICE_RUNNING, 0, 0);
        info!(
            component = "ah-service",
            "reported SERVICE_RUNNING to the SCM"
        );
    });

    let outcome = runtime.block_on(args.run_with_control(Some(stop), Some(on_ready)));

    report_status(SERVICE_STOP_PENDING, PENDING_WAIT_HINT_MS, 0);
    // Drop the runtime outside the status machine so lingering tasks
    // finish before we claim STOPPED.
    drop(runtime);

    let exit_code = match &outcome {
        Ok(()) => 0,
        Err(_) => 1,
    };
    if let Ok(mut slot) = SERVICE_RESULT.lock() {
        *slot = Some(outcome.map_err(|e| format!("{e:#}")));
    }
    report_status(SERVICE_STOPPED, 0, exit_code);
}

/// Entry point for `ah server enrollment-agent --windows-service`.
///
/// Must be called from a thread with no tokio runtime attached: it
/// blocks in `StartServiceCtrlDispatcherW` for the whole life of the
/// service, and `service_main` builds its own runtime.
pub fn run_service_dispatcher(args: EnrollmentAgentArgs, service_name: &str) -> Result<()> {
    SERVICE_ARGS
        .set(args)
        .map_err(|_| anyhow::anyhow!("the SCM dispatcher was already started in this process"))?;
    let _ = SERVICE_NAME.set(service_name.to_string());

    let mut wname = wide(service_name);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: wname.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: `table` is a NULL-terminated SERVICE_TABLE_ENTRYW array
    // whose name buffer (`wname`) outlives the call, and
    // `service_main` has the required signature. The call blocks until
    // every service in the table has reported STOPPED.
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        return Err(win32_err("StartServiceCtrlDispatcherW", last_error())).context(
            "this process was started with --windows-service but is not running under \
             the Windows Service Control Manager; the flag is set automatically by \
             `ah enroll daemon enable` and is not meant to be passed by hand",
        );
    }

    match SERVICE_RESULT.lock().ok().and_then(|mut s| s.take()) {
        Some(Ok(())) | None => Ok(()),
        Some(Err(msg)) => bail!("service body failed: {msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn wide_is_nul_terminated() {
        let w = wide("ah");
        assert_eq!(w, vec![b'a' as u16, b'h' as u16, 0]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn map_state_covers_the_four_documented_states() {
        assert_eq!(map_state(SERVICE_RUNNING), ServiceState::Running);
        assert_eq!(map_state(SERVICE_STOPPED), ServiceState::Stopped);
        assert_eq!(map_state(SERVICE_START_PENDING), ServiceState::StartPending);
        assert_eq!(map_state(SERVICE_STOP_PENDING), ServiceState::StopPending);
        assert_eq!(
            map_state(9999),
            ServiceState::Other("scm-state-9999".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn access_denied_error_names_the_missing_privilege() {
        let msg = format!("{}", win32_err("CreateServiceW", ERROR_ACCESS_DENIED));
        assert!(msg.contains("Administrator"), "{msg}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn other_errors_do_not_claim_an_elevation_problem() {
        let msg = format!(
            "{}",
            win32_err("OpenServiceW", ERROR_SERVICE_DOES_NOT_EXIST)
        );
        assert!(!msg.contains("Administrator"), "{msg}");
        assert!(msg.contains("1060"), "{msg}");
    }

    /// Opening the SCM read-only needs no privilege at all, so this
    /// must succeed on every Windows host including an unelevated CI
    /// runner. It is the cheapest proof that the `advapi32` linkage and
    /// the handle wrapper are wired correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn scm_can_be_opened_read_only_without_elevation() {
        let scm = open_scm(false).expect("OpenSCManagerW(SC_MANAGER_CONNECT)");
        // A service that certainly exists on every Windows install.
        let found = open_service(&scm, "Schedule", SERVICE_QUERY_STATUS)
            .expect("open the Task Scheduler service");
        assert!(found.is_some(), "the 'Schedule' service should exist");
        let st = query_status(&found.unwrap()).expect("query status");
        assert_ne!(st.dwCurrentState, 0, "SCM reported no state at all");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn absent_service_is_reported_as_not_installed_rather_than_an_error() {
        let scm = open_scm(false).expect("open scm");
        let found = open_service(
            &scm,
            "ah-nonexistent-service-m12-probe",
            SERVICE_QUERY_STATUS,
        )
        .expect("open of a missing service must not be an error");
        assert!(found.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn start_existing_service_reports_false_for_an_unregistered_name() {
        assert!(
            !start_existing_service("ah-nonexistent-service-m12-probe")
                .expect("probe an unregistered service"),
        );
    }
}
