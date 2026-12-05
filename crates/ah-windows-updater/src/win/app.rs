// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `check`, `stage`, `apply` and `verdict signature`: the Windows commands
//! (specs/Packaging.md, "Windows Updates"; bpp-windows-updater-question.md
//! §3.3–§3.9). Every decision is made by the platform-neutral modules; this
//! file sequences the system calls.

use super::files::{
    HeldFile, copy_new, create_new_file, create_private_dir, delete_file, ensure_parent_dirs,
    free_bytes, remove_dir,
};
use super::http::{Client, HttpError};
use super::log::Log;
use super::procs::{RunningProcess, pause, processes_under, wait_for_exit};
use super::util::{local_app_data, own_exe};
use super::{launch, msi, registry, rm, trust};
use crate::cli::{Command, emit};
use crate::constants::{
    EXIT_WAIT_SECONDS, FEED, HELPER_EXE_NAME, PUBLISHER_IDENTITY_EKU, PUBLISHER_ORGANIZATION,
    UPGRADE_CODE,
};
use crate::decision::{InstalledProduct, UpdateDecision, decide, select_installation};
use crate::disable::{DisableCheck, evaluate_disable, ignored_value_log_line};
use crate::feed::{msi_url, sums_url, validate_feed};
use crate::guard::format_process_names;
use crate::msiexec::{decode_log, interpret_exit_code, msiexec_arguments};
use crate::paths::{install_dir_from_helper, is_root, staged_dir, updates_root};
use crate::result::{LastResult, now_unix_seconds, rfc3339_utc};
use crate::status::{Failure, HelperStatus};
use crate::sums::{Arch, resolve_architecture};
use crate::verdict::{
    check_product_version, check_upgrade_code, checksum_mismatch_message,
    signature_refused_message, signature_verdict,
};
use crate::version::version_numbers;
use serde_json::{Value, json};
use std::io::Write;
use std::time::{Duration, Instant};

/// The largest `SHA256SUMS` the helper reads.
const SUMS_LIMIT: usize = 1 << 20;

/// Runs a Windows command.
pub fn run(cmd: &Command) -> HelperStatus {
    match cmd {
        Command::CheckJson => check(),
        Command::Stage => stage(),
        Command::Apply {
            install_dir,
            version,
            gui_pid,
        } => apply(install_dir, version, *gui_pid),
        Command::VerdictSignature {
            file,
            organization,
            identity_eku,
            no_eku_check,
        } => verdict_signature(
            file,
            organization.as_deref(),
            identity_eku.as_deref(),
            *no_eku_check,
        ),
        _ => HelperStatus::Usage,
    }
}

/// An installed version as the GUI shows it: Windows Installer's
/// `VersionString` (`0.7.0.0`) to its first three numbers.
fn display_version(v: &str) -> String {
    let [a, b, c] = version_numbers(v);
    format!("{a}.{b}.{c}")
}

/// Reads `DISABLE_AUTOUPDATER` from its three sources and logs ignored
/// values.
fn disable_check(log: &mut Log) -> DisableCheck {
    let check = evaluate_disable(&registry::disable_values());
    for (source, value) in &check.ignored {
        log.line(&ignored_value_log_line(*source, value));
    }
    check
}

fn native_arch() -> Result<Arch, Failure> {
    let native = registry::native_architecture();
    resolve_architecture(&native).ok_or_else(|| {
        Failure::new(
            HelperStatus::NetworkOrDisk,
            format!(
                "Agent Harbor has no Windows build for this computer's architecture ({native:?})"
            ),
        )
    })
}

fn http_failure(e: HttpError) -> Failure {
    Failure::new(HelperStatus::NetworkOrDisk, e.message)
}

/// Fetches `<feed>/latest/SHA256SUMS`; `Ok(None)` when it answers 404 (no
/// release published yet).
fn fetch_sums(client: &Client) -> Result<Option<String>, Failure> {
    match client.get_text(&sums_url(FEED), SUMS_LIMIT) {
        Ok(t) => Ok(Some(t)),
        Err(HttpError {
            status: Some(404), ..
        }) => Ok(None),
        Err(e) => Err(http_failure(e)),
    }
}

fn feed_ok() -> Result<(), Failure> {
    validate_feed(FEED).map_err(|e| Failure::new(HelperStatus::Refused, e))
}

// ----------------------------------------------------------------------
// check
// ----------------------------------------------------------------------

fn check() -> HelperStatus {
    let lad = local_app_data().ok();
    let mut log = Log::new(lad.as_deref());
    let disabled = disable_check(&mut log);
    if let Some(source) = disabled.disabled_by {
        emit(&json!({ "status": "disabled", "source": source.as_str() }));
        return HelperStatus::Disabled;
    }
    match check_inner() {
        Ok(v) => {
            emit(&v);
            HelperStatus::Done
        }
        Err(f) => {
            log.line(&format!("check: {}", f.reason));
            emit(&json!({ "status": "error", "reason": f.reason }));
            f.status
        }
    }
}

fn check_inner() -> Result<Value, Failure> {
    feed_ok()?;
    let exe = own_exe().map_err(|e| Failure::new(HelperStatus::NetworkOrDisk, e))?;
    let Some(install_dir) = install_dir_from_helper(&exe) else {
        return Ok(json!({ "status": "not-installed" }));
    };
    let products = msi::installed_products();
    let Some(inst) = select_installation(&products, &install_dir) else {
        return Ok(json!({ "status": "not-installed" }));
    };
    let installed = display_version(&inst.version);
    let arch = native_arch()?;
    let client = Client::new().map_err(http_failure)?;
    let Some(text) = fetch_sums(&client)? else {
        return Ok(json!({ "status": "up-to-date", "installed": installed }));
    };
    match decide(&inst.version, &text, arch) {
        Ok(UpdateDecision::Available(r)) => Ok(json!({
            "status": "available",
            "installed": installed,
            "version": r.version,
            "scope": inst.scope.as_str(),
            "installDir": install_dir,
        })),
        Ok(_) => Ok(json!({ "status": "up-to-date", "installed": installed })),
        Err(reason) => Err(Failure::new(
            HelperStatus::Refused,
            format!("{} cannot be used: {reason}", sums_url(FEED)),
        )),
    }
}

// ----------------------------------------------------------------------
// stage
// ----------------------------------------------------------------------

fn stage() -> HelperStatus {
    let lad = local_app_data().ok();
    let mut log = Log::new(lad.as_deref());
    let disabled = disable_check(&mut log);
    if let Some(source) = disabled.disabled_by {
        emit(&json!({ "status": "disabled", "source": source.as_str() }));
        return HelperStatus::Disabled;
    }
    match stage_inner(lad.as_deref(), &mut log) {
        Ok((helper, dir)) => {
            log.line(&format!("stage: staged {helper}"));
            emit(&json!({ "status": "staged", "helper": helper, "dir": dir }));
            HelperStatus::Done
        }
        Err(f) => {
            log.line(&format!("stage: {}", f.reason));
            emit(&json!({ "status": "error", "reason": f.reason }));
            f.status
        }
    }
}

fn stage_inner(lad: Option<&str>, log: &mut Log) -> Result<(String, String), Failure> {
    let disk = |e: String| Failure::new(HelperStatus::NetworkOrDisk, e);
    let lad = lad.ok_or_else(|| disk("%LOCALAPPDATA% cannot be found".to_string()))?;
    let exe = own_exe().map_err(disk)?;
    let root = updates_root(lad);
    ensure_parent_dirs(lad, &root).map_err(disk)?;
    let dir = create_private_dir(&root).map_err(disk)?;
    log.line(&format!("stage: created {dir}"));
    let helper = format!("{dir}\\{HELPER_EXE_NAME}");
    let fail = |f: Failure| {
        delete_file(&helper);
        remove_dir(&dir);
        f
    };
    copy_new(&exe, &helper).map_err(|e| fail(disk(e)))?;
    let held = HeldFile::open(&helper).map_err(|e| fail(disk(e)))?;
    // The copy is verified exactly as an MSI's signature: a tampered copy in
    // the user's profile is never run. With the identity EKU unrecorded this
    // refuses, as intended (specs/Packaging.md, "Gap: no signing
    // certificate yet").
    let facts = trust::signature_facts(held.handle(), &helper);
    let verdict = signature_verdict(
        Some(&facts),
        PUBLISHER_ORGANIZATION,
        PUBLISHER_IDENTITY_EKU,
        false,
    );
    drop(held);
    if !verdict.ok {
        return Err(fail(Failure::new(
            HelperStatus::Refused,
            format!(
                "The update helper is not signed by {PUBLISHER_ORGANIZATION} ({}). Nothing was installed.",
                verdict.reason
            ),
        )));
    }
    Ok((helper, dir))
}

// ----------------------------------------------------------------------
// apply
// ----------------------------------------------------------------------

/// How `apply` ended.
struct Outcome {
    status: HelperStatus,
    reason: Option<String>,
    msiexec_exit_code: Option<u32>,
    restart_required: bool,
}

impl From<Failure> for Outcome {
    fn from(f: Failure) -> Outcome {
        Outcome {
            status: f.status,
            reason: Some(f.reason),
            msiexec_exit_code: None,
            restart_required: false,
        }
    }
}

/// The state `apply` cleans up whatever happens.
struct ApplyRun {
    version: String,
    install_dir: String,
    local_app_data: Option<String>,
    log: Log,
    /// The downloaded package, deleted at the end.
    msi_path: Option<String>,
    /// The package held open against writing until `msiexec` exits.
    held: Option<HeldFile>,
    /// The `msiexec` log, once it ran.
    msiexec_log: Option<String>,
    /// Set once the GUI was told the package is verified (and so quits):
    /// from then on the app is relaunched at the end.
    relaunch: bool,
    last_progress: Option<(Instant, u64)>,
}

impl ApplyRun {
    fn event(&mut self, v: Value) {
        emit(&v);
    }

    fn progress(&mut self, received: u64, total: Option<u64>, done: bool) {
        let now = Instant::now();
        let due = match self.last_progress {
            None => true,
            Some((t, r)) => {
                done || now.duration_since(t) >= Duration::from_millis(250)
                    && received - r >= 1 << 20
            }
        };
        if due {
            self.last_progress = Some((now, received));
            self.event(json!({ "event": "downloading", "received": received, "total": total }));
        }
    }

    /// Deletes the package, writes `last-result.json`, reports, relaunches.
    fn finish(mut self, outcome: Outcome) -> HelperStatus {
        drop(self.held.take());
        if let Some(p) = self.msi_path.take() {
            delete_file(&p);
        }
        let reason = outcome.reason.clone();
        self.log.line(&format!(
            "apply {}: status {}{}",
            self.version,
            outcome.status.code(),
            reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default()
        ));
        if let Some(lad) = &self.local_app_data {
            let result = LastResult {
                version: self.version.clone(),
                status: outcome.status.code(),
                msiexec_exit_code: outcome.msiexec_exit_code,
                restart_required: outcome.restart_required,
                log: self.msiexec_log.clone().unwrap_or_else(|| self.log.path.clone()),
                reason: reason.clone(),
                finished_at: rfc3339_utc(now_unix_seconds()),
            };
            if let Err(e) = write_last_result(lad, &result) {
                self.log.line(&format!("last-result.json cannot be written: {e}"));
            }
        }
        self.event(json!({
            "event": "finished",
            "status": outcome.status.code(),
            "msiexecExitCode": outcome.msiexec_exit_code,
            "reason": reason,
        }));
        if self.relaunch {
            if let Err(e) = launch::relaunch_gui(&self.install_dir) {
                self.log.line(&format!("the app cannot be relaunched: {e}"));
            }
        }
        outcome.status
    }
}

fn write_last_result(lad: &str, result: &LastResult) -> Result<(), String> {
    let root = updates_root(lad);
    let path = format!("{root}\\last-result.json");
    let tmp = format!("{root}\\last-result.json.{}.tmp", std::process::id());
    let text = serde_json::to_string_pretty(result).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn apply(install_dir: &str, version: &str, gui_pid: u32) -> HelperStatus {
    let lad = local_app_data().ok();
    let mut run = ApplyRun {
        version: version.to_string(),
        install_dir: install_dir.trim_end_matches('\\').to_string(),
        local_app_data: lad.clone(),
        log: Log::new(lad.as_deref()),
        msi_path: None,
        held: None,
        msiexec_log: None,
        relaunch: false,
        last_progress: None,
    };
    run.log.line(&format!("apply {version} to {install_dir}"));
    let outcome = match apply_steps(&mut run, gui_pid) {
        Ok(o) => o,
        Err(f) => f.into(),
    };
    run.finish(outcome)
}

fn refused(reason: impl Into<String>) -> Failure {
    Failure::new(HelperStatus::Refused, reason)
}

fn disk(reason: impl Into<String>) -> Failure {
    Failure::new(HelperStatus::NetworkOrDisk, reason)
}

/// Everything that runs on the installation, in order; the caller cleans
/// up.
fn apply_steps(run: &mut ApplyRun, gui_pid: u32) -> Result<Outcome, Failure> {
    let lad = run
        .local_app_data
        .clone()
        .ok_or_else(|| disk("%LOCALAPPDATA% cannot be found"))?;

    // Never from the installation directory: only from the private copy.
    let exe = own_exe().map_err(disk)?;
    let Some(private_dir) = staged_dir(&exe, &lad) else {
        return Err(refused(format!(
            "apply runs only from its private copy under {}\\<random>\\; run stage first",
            updates_root(&lad)
        )));
    };

    let disabled = disable_check(&mut run.log);
    if disabled.disabled_by.is_some() {
        return Err(Failure::new(
            HelperStatus::Disabled,
            "Updates are turned off on this computer (DISABLE_AUTOUPDATER)",
        ));
    }
    if is_root(&run.install_dir) {
        return Err(refused(format!(
            "{} is not an installation directory",
            run.install_dir
        )));
    }
    feed_ok()?;

    // Step 4: re-read SHA256SUMS; stop unless the version asked for is still
    // the newest offered.
    run.event(json!({ "event": "checking" }));
    let products = msi::installed_products();
    let inst: InstalledProduct =
        select_installation(&products, &run.install_dir).cloned().ok_or_else(|| {
            refused(format!(
                "Windows Installer lists no Agent Harbor installation in {}",
                run.install_dir
            ))
        })?;
    let arch = native_arch()?;
    let client = Client::new().map_err(http_failure)?;
    let text = fetch_sums(&client)?.ok_or_else(|| {
        disk(format!(
            "No Windows release is published ({} answers 404)",
            sums_url(FEED)
        ))
    })?;
    let release = match decide(&inst.version, &text, arch) {
        Ok(UpdateDecision::Available(r)) => r,
        Ok(_) => {
            return Ok(Outcome {
                status: HelperStatus::Done,
                reason: Some(format!(
                    "Agent Harbor {} is up to date",
                    display_version(&inst.version)
                )),
                msiexec_exit_code: None,
                restart_required: false,
            });
        }
        Err(reason) => {
            return Err(refused(format!(
                "{} cannot be used: {reason}",
                sums_url(FEED)
            )));
        }
    };
    if release.version != run.version {
        return Err(refused(format!(
            "The feed now offers Agent Harbor {}, not {}; check for updates again.",
            release.version, run.version
        )));
    }

    // Download into the private directory, after the free-space check.
    let msi_path = format!("{private_dir}\\{}", release.file_name);
    let mut response = client
        .get(&msi_url(FEED, &release.version, &release.file_name))
        .map_err(http_failure)?;
    let total = response.content_length;
    if let Some(size) = total {
        let free = free_bytes(&private_dir).map_err(disk)?;
        if free < size.saturating_mul(2) {
            return Err(disk(format!(
                "The update needs {} MB free on the drive of {private_dir}; {} MB are free.",
                size.saturating_mul(2) / 1_000_000,
                free / 1_000_000
            )));
        }
    }
    let mut out = create_new_file(&msi_path).map_err(disk)?;
    run.msi_path = Some(msi_path.clone());
    let mut received: u64 = 0;
    let mut buf = vec![0u8; 1 << 16];
    run.progress(0, total, false);
    loop {
        let n = response.read(&mut buf).map_err(http_failure)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| disk(format!("{msi_path} cannot be written: {e}")))?;
        received += n as u64;
        run.progress(received, total, false);
    }
    out.sync_all().map_err(|e| disk(format!("{msi_path} cannot be written: {e}")))?;
    drop(out);
    drop(response);
    run.progress(received, total, true);
    if let Some(size) = total {
        if size != received {
            return Err(disk(format!(
                "The download is incomplete ({received} of {size} bytes). Nothing was installed."
            )));
        }
    } else {
        let free = free_bytes(&private_dir).map_err(disk)?;
        if free < received {
            return Err(disk(format!(
                "The update needs {} MB more free space on the drive of {private_dir}.",
                received / 1_000_000
            )));
        }
    }

    // Verify through a handle that shares nothing but reading, kept until
    // msiexec exits.
    let mut held = HeldFile::open(&msi_path).map_err(disk)?;
    let actual = held.sha256_hex().map_err(disk)?;
    if actual != release.hash {
        return Err(refused(checksum_mismatch_message(
            &release.file_name,
            &release.hash,
            &actual,
        )));
    }
    let facts = trust::signature_facts(held.handle(), &msi_path);
    let verdict = signature_verdict(
        Some(&facts),
        PUBLISHER_ORGANIZATION,
        PUBLISHER_IDENTITY_EKU,
        false,
    );
    if !verdict.ok {
        return Err(refused(signature_refused_message(
            PUBLISHER_ORGANIZATION,
            &verdict.reason,
        )));
    }
    let (upgrade_code, product_version) = msi::package_identity(&msi_path).map_err(refused)?;
    check_upgrade_code(&upgrade_code, UPGRADE_CODE).map_err(refused)?;
    check_product_version(&product_version, &release.version, &inst.version).map_err(refused)?;
    run.held = Some(held);
    run.log.line(&format!("{} is verified", release.file_name));
    run.event(json!({ "event": "verified", "version": release.version }));
    run.relaunch = true;

    // Step 6: wait for the GUI, then for nothing at all to run from the
    // installation directory. Nothing is ever closed from here.
    run.event(json!({ "event": "waiting" }));
    let deadline = Instant::now() + Duration::from_secs(EXIT_WAIT_SECONDS);
    wait_for_exit(gui_pid, deadline);
    loop {
        let running = running_from(&run.install_dir, &mut run.log)?;
        if running.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            let images: Vec<String> = running.iter().map(|p| p.image.clone()).collect();
            for p in &running {
                run.log.line(&format!("still running: {} (PID {})", p.image, p.pid));
            }
            let verb = if images.len() == 1 { "is" } else { "are" };
            return Err(Failure::new(
                HelperStatus::StillRunning,
                format!(
                    "Agent Harbor could not be updated: {} {verb} still running.",
                    format_process_names(&images)
                ),
            ));
        }
        pause();
    }

    // Step 7: msiexec, in the installation's scope and directory.
    run.log.ensure_dir().map_err(disk)?;
    let msiexec_log = format!("{}\\{}-msiexec.log", run.log.dir, run.log.stamp);
    let args = msiexec_arguments(inst.scope, &msi_path, &msiexec_log, &run.install_dir)
        .map_err(refused)?;
    run.event(json!({ "event": "installing", "scope": inst.scope.as_str() }));
    run.log.line(&format!("msiexec {args}"));
    run.msiexec_log = Some(msiexec_log.clone());
    let code =
        launch::run_msiexec(&args).map_err(|e| Failure::new(HelperStatus::MsiexecFailed, e))?;
    let log_text = (code == 1603)
        .then(|| std::fs::read(&msiexec_log).ok().map(|b| decode_log(&b)))
        .flatten();
    let outcome = interpret_exit_code(code, log_text.as_deref(), &msiexec_log);
    Ok(Outcome {
        status: outcome.status,
        reason: outcome.reason,
        msiexec_exit_code: Some(code),
        restart_required: outcome.restart_required,
    })
}

/// Every process running from the installation directory: by image path,
/// and through Restart Manager (which also sees other sessions). A
/// Restart Manager failure is logged; the image-path query still decides,
/// and the package guard refuses whatever both miss.
fn running_from(install_dir: &str, log: &mut Log) -> Result<Vec<RunningProcess>, Failure> {
    let mut found = processes_under(&[install_dir.to_string()])
        .map_err(|e| Failure::new(HelperStatus::StillRunning, e))?;
    match rm::processes_using(install_dir) {
        Ok(more) => {
            for p in more {
                if !found.iter().any(|f| f.pid == p.pid) {
                    found.push(p);
                }
            }
        }
        Err(e) => log.line(&format!("Restart Manager: {e}")),
    }
    Ok(found)
}

// ----------------------------------------------------------------------
// verdict signature
// ----------------------------------------------------------------------

fn verdict_signature(
    file: &str,
    organization: Option<&str>,
    identity_eku: Option<&str>,
    no_eku_check: bool,
) -> HelperStatus {
    let organization = organization.unwrap_or(PUBLISHER_ORGANIZATION);
    let identity_eku = identity_eku.unwrap_or(PUBLISHER_IDENTITY_EKU);
    let held = match HeldFile::open(file) {
        Ok(h) => h,
        Err(e) => {
            emit(&json!({ "ok": false, "reason": e }));
            return HelperStatus::NetworkOrDisk;
        }
    };
    let facts = trust::signature_facts(held.handle(), file);
    let v = signature_verdict(Some(&facts), organization, identity_eku, no_eku_check);
    emit(&json!({
        "ok": v.ok,
        "reason": v.reason,
        "status": facts.status,
        "subject": facts.signer.as_ref().map(|s| s.subject.clone()),
        "organization": facts.signer.as_ref().and_then(|s| crate::verdict::subject_organization(&s.subject)),
        "ekus": facts.signer.as_ref().map(|s| s.ekus.clone()).unwrap_or_default(),
        "timestamped": facts.timestamped,
    }));
    HelperStatus::Done
}
