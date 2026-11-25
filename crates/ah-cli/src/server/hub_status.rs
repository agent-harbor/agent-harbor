// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The appliance block of `ah server status`: what the runtime selection of
//! the OSS Hub appliance decided and whether it holds
//! (`specs/One-Click-Cloud-Launchers.md` § "Runtime Selection of TLS Mode and
//! Database (Appliance Image)" §3 "Observable outcomes" and §5; `specs/CLI/
//! server.md` § `ah server status`).
//!
//! [`collect`] reads only files the appliance's units already write (the
//! selection's tmpfs outputs, the record on the data volume, the certificates
//! of the selected mode, the small status file of `ah-hub-acme.service`) and
//! probes the SELECTED database only. [`SelectionStatus::render`] turns the
//! result into the lines `status` appends to its own output.
//!
//! The database probes are separate processes when `status` runs as root: the
//! hub's state belongs to the hub's account, and a read-only SQLite open as
//! root can create a `-shm` file the hub then cannot use, while PostgreSQL's
//! `peer` authentication maps the connecting account to the role. The child is
//! `ah server drop-privs-exec --user <owner> -- ah server status
//! --probe-database ...`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, TimeZone as _, Utc};
use serde::Serialize;

use super::hub_selection::{
    DatabaseBackend, Drift, LAUNCHER_ENV_DEFAULT, RUNTIME_DIR_DEFAULT, Record, RecordSource,
    SELECTION_DIR, TlsMode, detect_drift, read_launcher_env, read_record, record_file,
};

/// Where `status` looks. Every path is a field so the tests (and any library
/// consumer) can point it at a temporary hub.
#[derive(Debug, Clone)]
pub struct StatusPaths {
    /// The tmpfs directory of the selection and the ACME unit (`/run/ah-hub`).
    pub run_dir: PathBuf,
    /// The hub state directory (`/var/lib/ah`).
    pub state_dir: PathBuf,
    /// The launcher's selection input, compared with the record for drift.
    pub launcher_env: PathBuf,
}

impl StatusPaths {
    /// The appliance's paths; the state directory follows `AH_HUB_STATE_DIR`
    /// like the PID-file fallback does.
    pub fn from_env() -> Self {
        let state_dir = std::env::var_os(ah_rest_server::bootstrap_token::STATE_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map_or_else(
                || PathBuf::from(ah_rest_server::bootstrap_token::DEFAULT_STATE_DIR),
                PathBuf::from,
            );
        StatusPaths {
            run_dir: PathBuf::from(RUNTIME_DIR_DEFAULT),
            state_dir,
            launcher_env: PathBuf::from(LAUNCHER_ENV_DEFAULT),
        }
    }
}

/// The result of probing one database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Connectivity {
    pub ok: bool,
    pub detail: String,
}

/// The two database probes. Real ones are [`Probes::real`]; a test supplies
/// its own for what it cannot run (a PostgreSQL server).
pub struct Probes<'a> {
    pub sqlite: &'a dyn Fn(&Path) -> Connectivity,
    pub postgres: &'a dyn Fn(&str) -> Connectivity,
}

/// What `ah server status` knows about the selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct SelectionStatus {
    /// The message of a refused selection; then nothing else is set.
    pub refusal: Option<String>,
    /// Why the choice itself cannot be shown (an unreadable record and no
    /// outputs of the selection).
    pub note: Option<String>,
    pub tls_mode: Option<String>,
    /// Detail lines of the mode (domain, expiry, subject, fingerprint), as
    /// (label, value).
    pub tls_details: Vec<(String, String)>,
    pub database: Option<String>,
    pub database_connectivity: Option<Connectivity>,
    pub recorded_at: Option<String>,
    /// Why the record's facts are missing (not readable, unusable).
    pub record_problem: Option<String>,
    pub source: Option<String>,
    /// `None` when the env file matches the record.
    pub drift: Option<String>,
    /// The state of the last ACME run (`acme` mode only).
    pub acme: Option<String>,
}

impl SelectionStatus {
    /// The lines appended to the status output.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Some(refusal) = &self.refusal {
            out.push_str("selection: refused\n");
            out.push_str(refusal);
            out.push('\n');
            return out;
        }
        if let Some(note) = &self.note {
            out.push_str(&format!("selection: {note}\n"));
        }
        if let Some(mode) = &self.tls_mode {
            out.push_str(&format!("tls: {mode}\n"));
            for (label, value) in &self.tls_details {
                out.push_str(&format!("tls {label}: {value}\n"));
            }
        }
        if let Some(acme) = &self.acme {
            out.push_str(&format!("acme: {acme}\n"));
        }
        if let Some(database) = &self.database {
            out.push_str(&format!("database: {database}\n"));
        }
        if let Some(connectivity) = &self.database_connectivity {
            let word = if connectivity.ok { "ok" } else { "FAILED" };
            out.push_str(&format!(
                "database connectivity: {word} ({})\n",
                connectivity.detail
            ));
        }
        match (&self.recorded_at, &self.source, &self.record_problem) {
            (Some(at), Some(source), _) => {
                out.push_str(&format!("selection: recorded {at}, {source}\n"));
            }
            (_, _, Some(problem)) => out.push_str(&format!("selection: {problem}\n")),
            _ => {}
        }
        match &self.drift {
            None if self.tls_mode.is_some() && self.record_problem.is_none() => {
                out.push_str("selection drift: none\n");
            }
            None => {}
            Some(drift) => out.push_str(&format!("selection drift: {drift}\n")),
        }
        out
    }

    /// Whether something the operator must act on failed: a refused selection
    /// or a database that did not answer. A failed ACME run is not one: the
    /// mode was validly selected (spec section 3).
    pub fn failed(&self) -> bool {
        self.refusal.is_some() || self.database_connectivity.as_ref().is_some_and(|c| !c.ok)
    }
}

const SQLITE_RELATIVE: &str = "db/daemon.sqlite";
const SQLITE_PLAIN_HEADER: &[u8; 16] = b"SQLite format 3\0";
const ACME_STATUS_FILE: &str = "acme-status";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

/// What the record read gave.
enum RecordRead {
    Missing,
    Unreadable,
    Unusable(String),
    Present(Box<Record>),
}

fn read_the_record(state_dir: &Path) -> RecordRead {
    match std::fs::File::open(record_file(state_dir)) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return RecordRead::Unreadable;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return RecordRead::Missing,
        _ => {}
    }
    match read_record(state_dir) {
        Ok(Some(record)) => RecordRead::Present(Box::new(record)),
        Ok(None) => RecordRead::Missing,
        Err(refusal) => RecordRead::Unusable(refusal.to_string()),
    }
}

/// What was selected, from the record when it is readable (authoritative,
/// spec section 5) and from the selection's tmpfs outputs otherwise.
struct Chosen {
    tls: TlsMode,
    database: DatabaseBackend,
    domain: Option<String>,
    custom_cert: Option<String>,
}

fn chosen_from_record(record: &Record) -> Chosen {
    Chosen {
        tls: record.tls_mode,
        database: record.database,
        domain: record.domain.clone(),
        custom_cert: record.custom_cert_file.clone(),
    }
}

fn chosen_from_outputs(dir: &Path) -> Option<Chosen> {
    let tls = if dir.join("tls-internal-ca").exists() {
        TlsMode::InternalCa
    } else if dir.join("tls-acme").exists() {
        TlsMode::Acme
    } else if dir.join("tls-custom").exists() {
        TlsMode::Custom
    } else {
        return None;
    };
    let database = if dir.join("db-postgresql").exists() {
        DatabaseBackend::Postgresql
    } else if dir.join("db-sqlite").exists() {
        DatabaseBackend::Sqlite
    } else {
        return None;
    };
    let env_value = |key: &str| {
        read_trimmed(&dir.join("selection.env")).and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_string))
                .filter(|value| !value.is_empty())
        })
    };
    Some(Chosen {
        tls,
        database,
        domain: read_trimmed(&dir.join("domain")).filter(|domain| !domain.is_empty()),
        custom_cert: env_value("AH_SELECTED_CUSTOM_CERT_FILE"),
    })
}

/// A certificate's subject and end of validity.
struct CertInfo {
    subject: String,
    not_after: DateTime<Utc>,
}

/// The first certificate of the PEM file at `path`.
fn read_cert(path: &Path) -> Result<CertInfo, String> {
    let pem = std::fs::read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "{} is not readable by this user; run with sudo",
                path.display()
            )
        } else {
            format!("cannot read {}: {error}", path.display())
        }
    })?;
    let der = rustls_pemfile::certs(&mut pem.as_slice())
        .next()
        .ok_or_else(|| format!("{} holds no certificate", path.display()))?
        .map_err(|error| format!("cannot decode {}: {error}", path.display()))?;
    let (_, parsed) = x509_parser::parse_x509_certificate(der.as_ref())
        .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    let not_after = Utc
        .timestamp_opt(parsed.validity().not_after.timestamp(), 0)
        .single()
        .ok_or_else(|| format!("{} has an end of validity out of range", path.display()))?;
    Ok(CertInfo {
        subject: parsed.subject().to_string(),
        not_after,
    })
}

/// `2027-02-20T00:00:00Z (in 90 days)`, or `... (EXPIRED 21 days ago)`.
fn describe_expiry(not_after: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let stamp = not_after.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let left = not_after.signed_duration_since(now);
    let days = left.num_days();
    let relative = if left.num_seconds() < 0 {
        format!("EXPIRED {} days ago", -days)
    } else if days == 0 {
        "in less than a day".to_string()
    } else {
        format!("in {days} days")
    };
    format!("{stamp} ({relative})")
}

/// Add the expiry (and with `with_subject` the subject) of the certificate at
/// `path` to `details`, or the reason it cannot be read.
fn push_certificate(
    details: &mut Vec<(String, String)>,
    label: &str,
    path: &Path,
    with_subject: bool,
    now: DateTime<Utc>,
) {
    match read_cert(path) {
        Ok(info) => {
            if with_subject {
                details.push(("certificate subject".to_string(), info.subject));
            }
            details.push((label.to_string(), describe_expiry(info.not_after, now)));
        }
        Err(problem) => details.push(("certificate".to_string(), problem)),
    }
}

/// The certificate lines of the selected mode.
fn tls_details(chosen: &Chosen, state_dir: &Path, now: DateTime<Utc>) -> Vec<(String, String)> {
    let mut details = Vec::new();
    match chosen.tls {
        TlsMode::Custom => match &chosen.custom_cert {
            Some(path) => {
                push_certificate(
                    &mut details,
                    "certificate expires",
                    Path::new(path),
                    true,
                    now,
                );
            }
            None => {
                details.push((
                    "certificate".into(),
                    "the record names no certificate file".into(),
                ));
            }
        },
        TlsMode::Acme => {
            let domain = chosen.domain.clone().unwrap_or_default();
            details.push(("domain".to_string(), domain.clone()));
            let crt = state_dir.join("acme/certificates").join(format!("{domain}.crt"));
            // The domain went through the selector's character check; a name
            // with a separator would not be a file name, so it names no file.
            if domain.is_empty() || domain.contains('/') || !crt.exists() {
                details.push((
                    "certificate".to_string(),
                    "none issued yet (port 443 serves a placeholder)".to_string(),
                ));
            } else {
                push_certificate(&mut details, "certificate expires", &crt, false, now);
            }
        }
        TlsMode::InternalCa => {
            let dir = state_dir.join("identity/tls-internal");
            let root = dir.join("root-ca.crt");
            match ah_rest_server::tls_internal::root_fingerprint_of_file(&root) {
                Ok(fingerprint) => details.push(("root fingerprint".to_string(), fingerprint)),
                Err(error) => details.push(("root fingerprint".to_string(), format!("{error:#}"))),
            }
            push_certificate(&mut details, "root expires", &root, false, now);
            push_certificate(
                &mut details,
                "certificate expires",
                &dir.join("server-chain.crt"),
                false,
                now,
            );
        }
    }
    details
}

/// The state of the last `ah-hub-acme.service` run, from the status file the
/// unit writes (`<state> <time> <message>`).
fn acme_state(run_dir: &Path) -> String {
    let Some(text) = read_trimmed(&run_dir.join(ACME_STATUS_FILE)) else {
        return "no run has finished yet".to_string();
    };
    let mut parts = text.splitn(3, ' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(state @ ("ok" | "failed")), Some(at), message) => {
            format!(
                "last run {state} at {at}: {}",
                message.unwrap_or("no message")
            )
        }
        _ => format!("unrecognised status file: {text}"),
    }
}

fn drift_text(drift: &Drift) -> Option<String> {
    match drift {
        Drift::None => None,
        Drift::Changed(keys) => Some(format!(
            "changed {}; the recorded choice stays in force",
            keys.join(" ")
        )),
        Drift::Invalid(message) => Some(format!(
            "the launcher file is invalid now ({message}); the recorded choice stays in force"
        )),
    }
}

/// The drift of the launcher file against the record, as it is now. A file
/// this user cannot read is not drift, it is unknown.
fn live_drift(record: &Record, launcher_env: &Path) -> Option<String> {
    if matches!(
        std::fs::File::open(launcher_env),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied
    ) {
        return Some("not checked (the launcher file is not readable by this user)".to_string());
    }
    drift_text(&detect_drift(record, &read_launcher_env(launcher_env)))
}

/// The drift recorded by the last run of the selection unit, for a status
/// that cannot read the record.
fn boot_drift(dir: &Path) -> Option<String> {
    let text = read_trimmed(&dir.join("drift"))?;
    Some(match text.strip_prefix("changed ") {
        Some(keys) => format!("changed {keys}; the recorded choice stays in force"),
        None => format!("{text}; the recorded choice stays in force"),
    })
}

/// Collect the appliance block, or `None` on a machine that is not the
/// appliance (no selection outputs and no record).
pub fn collect(
    paths: &StatusPaths,
    now: DateTime<Utc>,
    probes: &Probes<'_>,
) -> Option<SelectionStatus> {
    let outputs = paths.run_dir.join(SELECTION_DIR);
    let record = read_the_record(&paths.state_dir);
    if !outputs.is_dir() && matches!(record, RecordRead::Missing) {
        return None;
    }
    let mut status = SelectionStatus::default();
    if let Some(refusal) = read_trimmed(&outputs.join("refusal")) {
        status.refusal = Some(refusal);
        return Some(status);
    }

    let chosen = match &record {
        RecordRead::Present(record) => Some(chosen_from_record(record)),
        _ => chosen_from_outputs(&outputs),
    };
    match &record {
        RecordRead::Present(record) => {
            status.recorded_at = Some(record.recorded_at.clone());
            status.source = Some(
                match record.source {
                    RecordSource::LauncherDocument => "from the launcher document",
                    RecordSource::AdoptedVolume => "from a volume adopted without a record",
                }
                .to_string(),
            );
            status.drift = live_drift(record, &paths.launcher_env);
        }
        RecordRead::Unreadable => {
            status.record_problem =
                Some("the record is not readable by this user; run with sudo".to_string());
            status.drift = boot_drift(&outputs);
        }
        RecordRead::Unusable(message) => {
            status.record_problem = Some(format!("the record is unusable: {message}"));
            status.drift = boot_drift(&outputs);
        }
        RecordRead::Missing => {
            // The record is readable and absent: before the first selection of
            // a volume, or after `ah server hub-select --reset` (which removes
            // the record and leaves this boot's tmpfs outputs alone). Either
            // way there is no recorded choice for a drift file of the boot to
            // be a drift from, and "the recorded choice stays in force" would
            // be false, so none is reported. Only a record this user cannot
            // read or that is unusable falls back to the boot's drift above.
            status.record_problem = Some("no record has been written".to_string());
        }
    }

    let Some(chosen) = chosen else {
        status.note = Some(format!(
            "the choice is not available (no outputs of the selection under {})",
            outputs.display()
        ));
        return Some(status);
    };
    status.tls_mode = Some(chosen.tls.as_str().to_string());
    status.tls_details = tls_details(&chosen, &paths.state_dir, now);
    if chosen.tls == TlsMode::Acme {
        status.acme = Some(acme_state(&paths.run_dir));
    }
    status.database = Some(chosen.database.as_str().to_string());
    // The selected database only (spec section 3).
    status.database_connectivity = Some(match chosen.database {
        DatabaseBackend::Sqlite => (probes.sqlite)(&paths.state_dir.join(SQLITE_RELATIVE)),
        DatabaseBackend::Postgresql => match postgres_url(&outputs) {
            Some(url) => (probes.postgres)(&url),
            None => Connectivity {
                ok: false,
                detail: format!(
                    "{} has no AH_HUB_POSTGRES_URL",
                    outputs.join("hub.env").display()
                ),
            },
        },
    });
    Some(status)
}

fn postgres_url(outputs: &Path) -> Option<String> {
    read_trimmed(&outputs.join("hub.env"))?
        .lines()
        .find_map(|line| line.strip_prefix("AH_HUB_POSTGRES_URL=").map(str::to_string))
        .filter(|url| !url.is_empty())
}

// ---------------------------------------------------------------------------
// The database probes
// ---------------------------------------------------------------------------

fn fail(detail: impl Into<String>) -> Connectivity {
    Connectivity {
        ok: false,
        detail: detail.into(),
    }
}

/// Check the SQLite file at `path` in this process: opened read-only, then
/// `PRAGMA quick_check` (the integrity check without the cross-checks of the
/// indexes against the tables, which a hub with a large database could not
/// afford at every `status`). A file without the plain SQLite header is the
/// daemon's encrypted database; its key is the hub's, so it is reported as not
/// checked rather than as sound.
pub fn probe_sqlite(path: &Path) -> Connectivity {
    use std::io::Read as _;
    let mut header = [0u8; 16];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    if let Err(error) = read {
        return fail(format!("cannot read {}: {error}", path.display()));
    }
    if &header != SQLITE_PLAIN_HEADER {
        return Connectivity {
            ok: true,
            detail: format!(
                "{} is encrypted (no plain SQLite header), so its integrity is not checked here; the hub's own readiness covers it",
                path.display()
            ),
        };
    }
    let connection = match rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(error) => return fail(format!("cannot open {}: {error}", path.display())),
    };
    let _ = connection.busy_timeout(Duration::from_secs(5));
    let mut statement = match connection.prepare("PRAGMA quick_check") {
        Ok(statement) => statement,
        Err(error) => return fail(format!("{}: {error}", path.display())),
    };
    let rows: Result<Vec<String>, _> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .and_then(|rows| rows.collect());
    match rows {
        Ok(rows) if rows == ["ok"] => Connectivity {
            ok: true,
            detail: format!("integrity check passed, {}", path.display()),
        },
        Ok(rows) => fail(format!("{}: {}", path.display(), rows.join("; "))),
        Err(error) => fail(format!("{}: {error}", path.display())),
    }
}

/// Connect to the PostgreSQL at `url` in this process, as the account this
/// process runs as (`peer` authentication maps it to the role).
pub async fn probe_postgres(url: &str) -> Connectivity {
    use sqlx::Connection as _;
    let attempt = async {
        let mut connection = sqlx::PgConnection::connect(url).await?;
        let row: (String, String) =
            sqlx::query_as("SELECT current_user::text, current_setting('server_version')")
                .fetch_one(&mut connection)
                .await?;
        Ok::<_, sqlx::Error>(row)
    };
    match tokio::time::timeout(Duration::from_secs(10), attempt).await {
        Ok(Ok((role, version))) => Connectivity {
            ok: true,
            detail: format!("connected as {role} over the local socket, PostgreSQL {version}"),
        },
        Ok(Err(error)) => fail(format!("cannot connect: {error}")),
        Err(_) => fail("cannot connect: no answer within 10 s"),
    }
}

/// The `user=` of a PostgreSQL URL: the role, which is also the account that
/// `peer` authentication needs.
fn url_role(url: &str) -> Option<&str> {
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("user="))
        .filter(|user| !user.is_empty())
}

/// What a probe child printed: `ok: <detail>` or `error: <detail>`.
pub fn parse_probe_output(stdout: &str, stderr: &str, success: bool) -> Connectivity {
    let line = stdout.lines().next().unwrap_or("").trim();
    if let Some(detail) = line.strip_prefix("ok: ") {
        return Connectivity {
            ok: true,
            detail: detail.to_string(),
        };
    }
    if let Some(detail) = line.strip_prefix("error: ") {
        return fail(detail);
    }
    let stderr = stderr.trim();
    fail(format!(
        "the probe {} and printed {}",
        if success { "ended" } else { "failed" },
        if stderr.is_empty() {
            "nothing".to_string()
        } else {
            stderr.to_string()
        }
    ))
}

/// Run `ah server status --probe-database <kind> --probe-target <target>` as
/// the account `user` and read its verdict.
fn probe_as(user: &str, kind: &str, target: &str) -> Connectivity {
    use std::io::Read as _;
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => return fail(format!("cannot find this executable: {error}")),
    };
    let mut child = match std::process::Command::new(&exe)
        .args(["server", "drop-privs-exec", "--user", user, "--"])
        .arg(&exe)
        .args([
            "server",
            "status",
            "--probe-database",
            kind,
            "--probe-target",
            target,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return fail(format!("cannot start the probe as {user}: {error}")),
    };
    let status = match wait_timeout::ChildExt::wait_timeout(&mut child, PROBE_TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return fail(format!(
                "the probe as {user} did not finish within {} s",
                PROBE_TIMEOUT.as_secs()
            ));
        }
        Err(error) => return fail(format!("cannot wait for the probe as {user}: {error}")),
    };
    let (mut out, mut err) = (String::new(), String::new());
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut err);
    }
    parse_probe_output(&out, &err, status.success())
}

fn account_of_uid(uid: u32) -> Option<String> {
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .ok()
        .flatten()
        .map(|u| u.name)
}

fn real_sqlite(path: &Path) -> Connectivity {
    use std::os::unix::fs::MetadataExt as _;
    let owner = std::fs::metadata(path).ok().map(|metadata| metadata.uid());
    match owner {
        Some(uid) if nix::unistd::geteuid().is_root() && uid != 0 => match account_of_uid(uid) {
            Some(user) => probe_as(&user, "sqlite", &path.display().to_string()),
            None => fail(format!(
                "{} belongs to uid {uid}, which has no account",
                path.display()
            )),
        },
        _ => probe_sqlite(path),
    }
}

fn real_postgres(url: &str) -> Connectivity {
    if nix::unistd::geteuid().is_root() {
        return match url_role(url) {
            Some(user) => probe_as(user, "postgresql", url),
            None => fail(
                "the PostgreSQL URL names no role (user=), so there is no account to connect as",
            ),
        };
    }
    // A dedicated thread and runtime: `status` may be inside a tokio runtime.
    let url = url.to_string();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map(|runtime| runtime.block_on(probe_postgres(&url)))
            .unwrap_or_else(|error| fail(format!("cannot start a runtime: {error}")))
    })
    .join()
    .unwrap_or_else(|_| fail("the probe thread panicked"))
}

impl Probes<'static> {
    /// The probes the appliance uses.
    pub fn real() -> Self {
        Probes {
            sqlite: &real_sqlite,
            postgres: &real_postgres,
        }
    }
}

/// The hidden `--probe-database` mode of `ah server status`: probe `target`
/// in this process and print `ok: <detail>` or `error: <detail>`. Returns the
/// exit code.
pub async fn run_probe(kind: &str, target: &str) -> i32 {
    use std::io::Write as _;
    let result = match kind {
        "sqlite" => probe_sqlite(Path::new(target)),
        "postgresql" => probe_postgres(target).await,
        other => fail(format!("unknown database kind {other:?}")),
    };
    let one_line = result.detail.replace(['\n', '\r'], " ");
    let (word, code) = if result.ok { ("ok", 0) } else { ("error", 1) };
    // The parent reads this line from a pipe; a closed pipe changes nothing
    // about the verdict, so a failed write is not an error here.
    let _ = writeln!(std::io::stdout().lock(), "{word}: {one_line}");
    code
}

#[cfg(test)]
#[path = "hub_status_tests.rs"]
mod tests;
