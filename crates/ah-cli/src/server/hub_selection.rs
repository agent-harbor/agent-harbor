// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime selection of the OSS Hub appliance's TLS mode and database
//! (`specs/One-Click-Cloud-Launchers.md` § "Runtime Selection of TLS Mode and
//! Database (Appliance Image)"; the command is `ah server hub-select`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where the launcher document writes the selection input.
pub const LAUNCHER_ENV_DEFAULT: &str = "/etc/ah/hub-launcher.env";
/// The file that carries `AH_TLS_SANS`.
pub const TLS_ENV_DEFAULT: &str = "/etc/ah/hub-tls.env";
/// The tmpfs directory the outputs go under.
pub const RUNTIME_DIR_DEFAULT: &str = "/run/ah-hub";
/// The mount table the volume check reads (PID 1's, see [`require_mount_point`]).
pub const MOUNTINFO_DEFAULT: &str = "/proc/1/mountinfo";
/// The record, relative to the state directory.
/// The kernel's memory report, read for the PostgreSQL minimum.
pub const MEMINFO_DEFAULT: &str = "/proc/meminfo";

/// The least `MemTotal` at which a NEW selection accepts PostgreSQL.
///
/// The spec recommends the PostgreSQL profile for hosts of at least 8 GiB
/// (§ Database Profile Selection). Clouds sell "8 GiB" and the kernel reports
/// 7.4 to 7.9 GiB of it as `MemTotal` (it keeps the rest for itself and the
/// firmware), so the threshold is 7 GiB: every instance of the 8 GiB class
/// passes and the 4 GiB class (about 3.8 GiB reported) does not.
pub const POSTGRES_MIN_MEMORY_MIB_DEFAULT: u64 = 7168;

pub const RECORD_FILE: &str = "config/hub-selection.toml";
/// The outputs directory, relative to the runtime directory.
pub const SELECTION_DIR: &str = "selection";
/// The only record schema this build writes and reads.
pub const RECORD_SCHEMA_VERSION: u32 = 1;

/// A refusal of the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub key: String,
    pub problem: String,
    pub remedy: String,
}

impl Refusal {
    pub fn new(
        key: impl Into<String>,
        problem: impl Into<String>,
        remedy: impl Into<String>,
    ) -> Self {
        Refusal {
            key: key.into(),
            problem: problem.into(),
            remedy: remedy.into(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ah-hub-selection refused: {}: {} ({})",
            self.key, self.problem, self.remedy
        )
    }
}

impl std::error::Error for Refusal {}

/// The `AH_TLS_MODE` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsModeRequest {
    Auto,
    Acme,
    InternalCa,
    Custom,
}

/// The resolved TLS mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    InternalCa,
    Acme,
    Custom,
}

impl TlsMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TlsMode::InternalCa => "internal-ca",
            TlsMode::Acme => "acme",
            TlsMode::Custom => "custom",
        }
    }
}

/// The database backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseBackend {
    Sqlite,
    Postgresql,
}

impl DatabaseBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            DatabaseBackend::Sqlite => "sqlite",
            DatabaseBackend::Postgresql => "postgresql",
        }
    }
}

/// The validated contents of `hub-launcher.env`, defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInputs {
    pub tls_mode: TlsModeRequest,
    pub public_domain: Option<String>,
    pub acme_email: Option<String>,
    pub custom_cert_file: Option<String>,
    pub custom_key_file: Option<String>,
    pub database_backend: DatabaseBackend,
}

/// What [`resolve`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub tls_mode: TlsMode,
    pub domain: Option<String>,
    pub email: Option<String>,
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
    pub database: DatabaseBackend,
    pub ignored: Vec<&'static str>,
}

/// What [`check_volume`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeAdoption {
    Fresh,
    Adopted,
}

/// Where the recorded choice came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordSource {
    LauncherDocument,
    AdoptedVolume,
}

/// The normalised input stored in the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordInput {
    pub tls_mode: String,
    pub public_domain: String,
    pub acme_email: String,
    pub custom_cert_file: String,
    pub custom_key_file: String,
    pub database_backend: String,
}

/// `config/hub-selection.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema_version: u32,
    pub recorded_at: String,
    pub source: RecordSource,
    pub tls_mode: TlsMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_cert_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_key_file: Option<String>,
    pub database: DatabaseBackend,
    pub ignored: Vec<String>,
    pub input_digest: String,
    pub input: RecordInput,
}

/// A changed env file, compared with the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    None,
    Changed(Vec<&'static str>),
    Invalid(String),
}

/// Everything [`run_selection`] needs from outside.
#[derive(Debug, Clone)]
pub struct SelectOptions {
    pub launcher_env: PathBuf,
    pub tls_env: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub mountinfo: PathBuf,
    /// The kernel's memory report ([`MEMINFO_DEFAULT`]).
    pub meminfo: PathBuf,
    /// The least `MemTotal`, in MiB, at which a new selection accepts
    /// PostgreSQL; 0 turns the check off ([`POSTGRES_MIN_MEMORY_MIB_DEFAULT`]).
    pub postgres_min_memory_mib: u64,
    pub owner: Option<(u32, u32)>,
    pub postgres_url: Option<String>,
    /// Whether the hub runs as one replica of several (`AH_COORDINATION_MODE`
    /// is `db-claimed`). With [`Self::postgres_url`] and a PostgreSQL choice,
    /// the volume is a replica's ([`check_replica_volume`]).
    pub coordination_db_claimed: bool,
    pub now: String,
}

/// What [`run_selection`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub record: Record,
    pub recorded_now: bool,
    pub drift: Drift,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// The setting keys
// ---------------------------------------------------------------------------

const KEY_TLS_MODE: &str = "AH_TLS_MODE";
const KEY_DOMAIN: &str = "AH_PUBLIC_DOMAIN";
const KEY_EMAIL: &str = "AH_ACME_EMAIL";
const KEY_CERT: &str = "AH_TLS_CUSTOM_CERT_FILE";
const KEY_KEY: &str = "AH_TLS_CUSTOM_KEY_FILE";
const KEY_DATABASE: &str = "AH_DATABASE_BACKEND";
const KEY_SANS: &str = "AH_TLS_SANS";

/// The six keys of `hub-launcher.env`, in the sorted order the normalised
/// input, the digest and every list of keys use.
const KEYS: [&str; 6] = [
    KEY_EMAIL,
    KEY_DATABASE,
    KEY_DOMAIN,
    KEY_CERT,
    KEY_KEY,
    KEY_TLS_MODE,
];

/// The line a refusal of the record gives as its remedy.
const RECORD_REMEDY: &str = "stop the hub, then run `ah server hub-select --reset` (it removes \
     /var/lib/ah/config/hub-selection.toml) to select again; the database is never migrated by \
     this path";

fn io_refusal(key: impl Into<String>, what: &str, error: &std::io::Error) -> Refusal {
    Refusal::new(
        key,
        format!("{what}: {error}"),
        "fix the path or its permissions, then restart ah-hub-selection.service",
    )
}

/// Allowed values of one setting, per § 1 of the spec. `Ok(())` for an
/// acceptable non-empty value.
fn check_domain(value: &str) -> Result<(), String> {
    if value.len() > 253 {
        return Err(format!(
            "is {} characters long; a DNS name has at most 253",
            value.len()
        ));
    }
    if let Some(bad) =
        value.chars().find(|c| !(c.is_ascii_alphanumeric() || *c == '.' || *c == '-'))
    {
        return Err(format!(
            "contains {bad:?}; a DNS name uses only ASCII letters, digits, `.` and `-`"
        ));
    }
    Ok(())
}

fn check_email(value: &str) -> Result<(), String> {
    if let Some(bad) = value
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '+' | '_' | '-')))
    {
        return Err(format!(
            "contains {bad:?}; allowed are ASCII letters, digits and `@ . + _ -`"
        ));
    }
    match value.split_once('@') {
        Some((local, domain))
            if !local.is_empty() && !domain.is_empty() && !domain.contains('@') =>
        {
            Ok(())
        }
        _ => Err("must be one address with exactly one `@` and text on both sides".to_string()),
    }
}

fn check_path(value: &str) -> Result<(), String> {
    if !value.starts_with('/') {
        return Err("must be an absolute path".to_string());
    }
    if let Some(bad) = value
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_')))
    {
        return Err(format!(
            "contains {bad:?}; allowed are ASCII letters, digits and `/ . - _`"
        ));
    }
    Ok(())
}

fn bad_value(key: &str, problem: String, remedy: &str) -> Refusal {
    Refusal::new(key, problem, remedy)
}

/// Build the validated inputs from raw values (an absent or empty value means
/// the key's default). Shared by the file parser and the record validator, so
/// both accept exactly the values of § 1.
fn inputs_from_values(values: &BTreeMap<&str, String>) -> Result<LauncherInputs, Refusal> {
    let get = |key: &str| values.get(key).map(String::as_str).filter(|v| !v.is_empty());

    let tls_mode = match get(KEY_TLS_MODE) {
        None | Some("auto") => TlsModeRequest::Auto,
        Some("acme") => TlsModeRequest::Acme,
        Some("internal-ca") => TlsModeRequest::InternalCa,
        Some("custom") => TlsModeRequest::Custom,
        Some(other) => {
            return Err(bad_value(
                KEY_TLS_MODE,
                format!("unknown value {other:?}"),
                "use one of auto, acme, internal-ca, custom (or leave it empty for auto)",
            ));
        }
    };
    let database_backend = match get(KEY_DATABASE) {
        None | Some("sqlite") => DatabaseBackend::Sqlite,
        Some("postgresql") => DatabaseBackend::Postgresql,
        Some(other) => {
            return Err(bad_value(
                KEY_DATABASE,
                format!("unknown value {other:?}"),
                "use sqlite or postgresql (or leave it empty for sqlite)",
            ));
        }
    };
    let checked = |key: &str,
                   check: fn(&str) -> Result<(), String>,
                   remedy: &str|
     -> Result<Option<String>, Refusal> {
        match get(key) {
            None => Ok(None),
            Some(value) => check(value)
                .map(|()| Some(value.to_string()))
                .map_err(|problem| bad_value(key, problem, remedy)),
        }
    };
    // DNS names are case-insensitive: the normalised input is lower case, so a
    // launcher that changes only the case does not look like drift.
    let public_domain = checked(
        KEY_DOMAIN,
        check_domain,
        "give a DNS name such as hub.example.com",
    )?
    .map(|domain| domain.to_ascii_lowercase());
    let acme_email = checked(
        KEY_EMAIL,
        check_email,
        "give one address such as ops@example.com",
    )?;
    let custom_cert_file = checked(
        KEY_CERT,
        check_path,
        "give an absolute path such as /etc/ah/tls/hub.crt",
    )?;
    let custom_key_file = checked(
        KEY_KEY,
        check_path,
        "give an absolute path such as /etc/ah/tls/hub.key",
    )?;
    Ok(LauncherInputs {
        tls_mode,
        public_domain,
        acme_email,
        custom_cert_file,
        custom_key_file,
        database_backend,
    })
}

impl TlsModeRequest {
    fn as_str(self) -> &'static str {
        match self {
            TlsModeRequest::Auto => "auto",
            TlsModeRequest::Acme => "acme",
            TlsModeRequest::InternalCa => "internal-ca",
            TlsModeRequest::Custom => "custom",
        }
    }
}

impl LauncherInputs {
    /// The value of one key in its normalised form (see
    /// [`Self::normalised_text`]); empty for an absent value.
    fn value(&self, key: &str) -> String {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        match key {
            KEY_TLS_MODE => self.tls_mode.as_str().to_string(),
            KEY_DOMAIN => text(&self.public_domain),
            KEY_EMAIL => text(&self.acme_email),
            KEY_CERT => text(&self.custom_cert_file),
            KEY_KEY => text(&self.custom_key_file),
            KEY_DATABASE => self.database_backend.as_str().to_string(),
            other => unreachable!("not a selection key: {other}"),
        }
    }

    /// The **normalised input** that the drift digest covers: the six keys of
    /// the contract in sorted order, one `KEY=value` line each, an absent or
    /// empty value written as an empty value, the defaults filled in
    /// (`AH_TLS_MODE=auto`, `AH_DATABASE_BACKEND=sqlite`) and the domain lower
    /// case. Comments, blank lines, the order of the lines and a default
    /// spelled out or left out therefore never change it; every setting that
    /// can change the choice does.
    pub fn normalised_text(&self) -> String {
        KEYS.iter().map(|key| format!("{key}={}\n", self.value(key))).collect()
    }

    /// `sha256:<hex>` of [`Self::normalised_text`].
    pub fn digest(&self) -> String {
        use sha2::{Digest as _, Sha256};
        format!(
            "sha256:{}",
            hex::encode(Sha256::digest(self.normalised_text().as_bytes()))
        )
    }
}

// ---------------------------------------------------------------------------
// (1) The strict parser
// ---------------------------------------------------------------------------

/// Parse `hub-launcher.env` as § 1 defines it: blank lines and lines starting
/// with `#` are ignored; every other line is `KEY=value` with no quoting, no
/// `export` and no whitespace around `=`. A malformed line, a duplicate key, a
/// key outside the six of the contract or a value outside § 1 is a refusal; a
/// key that is absent or empty means its default.
pub fn parse_launcher_env(text: &str) -> Result<LauncherInputs, Refusal> {
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    let mut first_seen: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, line) in text.split('\n').enumerate() {
        let number = index + 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let malformed = || {
            Refusal::new(
                format!("line {number}"),
                format!(
                    "{line:?} is not `KEY=value` (no quoting, no `export`, no whitespace around `=`)"
                ),
                "write one KEY=value per line; only blank lines and lines starting with # may differ",
            )
        };
        let Some((key, value)) = line.split_once('=') else {
            return Err(malformed());
        };
        let well_formed = key.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !well_formed {
            return Err(malformed());
        }
        let Some(known) = KEYS.iter().find(|known| **known == key) else {
            return Err(Refusal::new(
                key,
                format!("line {number}: not a key of the selection contract"),
                format!(
                    "remove it, or use an image that understands it; the keys are {}",
                    KEYS.join(", ")
                ),
            ));
        };
        if let Some(first) = first_seen.insert(known, number) {
            return Err(Refusal::new(
                *known,
                format!("duplicate key (lines {first} and {number})"),
                "give each key once",
            ));
        }
        values.insert(known, value.to_string());
    }
    inputs_from_values(&values)
}

/// Read and parse the launcher file. An absent file is a refusal, not a
/// request for the defaults: an operator who wants them writes an empty file.
pub fn read_launcher_env(path: &Path) -> Result<LauncherInputs, Refusal> {
    let key = path.display().to_string();
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Refusal::new(
                key,
                "the launcher environment file does not exist (cloud-init has not written it, or the launcher did not send it)",
                "create it; an operator who wants the defaults writes an empty file, because an absent file is not read as a request for the weakest mode",
            ));
        }
        Err(error) => {
            return Err(io_refusal(
                key,
                "cannot read the launcher environment file",
                &error,
            ));
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| {
        Refusal::new(
            key.clone(),
            "the file is not valid UTF-8",
            "rewrite it as ASCII KEY=value lines",
        )
    })?;
    parse_launcher_env(&text)
}

/// Check the one value of `hub-tls.env` the selector looks at: `AH_TLS_SANS`
/// has only ASCII letters, digits and `. : - _` and commas. Other lines are
/// not this file's selection business and are left alone.
pub fn check_tls_sans_env(text: &str) -> Result<(), Refusal> {
    for line in text.split('\n') {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((KEY_SANS, value)) = line.split_once('=') else {
            continue;
        };
        if let Some(bad) = value
            .chars()
            .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '_' | ',')))
        {
            return Err(Refusal::new(
                KEY_SANS,
                format!(
                    "contains {bad:?}; allowed are ASCII letters, digits and `. : - _`, comma separated"
                ),
                "write the addresses and names the certificate must cover as a comma-separated list",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// (2) The resolver and the custom files
// ---------------------------------------------------------------------------

/// Resolve the mode and the database as § 1 and § 2 say: `AH_TLS_MODE` other
/// than `auto` forces a mode; with `auto` the mode is **custom** when a
/// certificate and key are given, else **acme** when a public domain is given,
/// else **internal-ca**. A mode that lacks what it needs is refused: there is
/// no fallback to a weaker mode. Parameters that do not belong to the
/// resolved mode are not an error: they are listed in `ignored`.
pub fn resolve(inputs: &LauncherInputs) -> Result<Selection, Refusal> {
    let cert = inputs.custom_cert_file.is_some();
    let key = inputs.custom_key_file.is_some();
    if cert != key {
        let (given, missing) = if cert {
            (KEY_CERT, KEY_KEY)
        } else {
            (KEY_KEY, KEY_CERT)
        };
        return Err(Refusal::new(
            missing,
            format!(
                "{given} is given without {missing}; a certificate and its key come as a pair in every mode"
            ),
            format!("give both {KEY_CERT} and {KEY_KEY}, or neither"),
        ));
    }
    let tls_mode = match inputs.tls_mode {
        TlsModeRequest::Acme => TlsMode::Acme,
        TlsModeRequest::InternalCa => TlsMode::InternalCa,
        TlsModeRequest::Custom => TlsMode::Custom,
        TlsModeRequest::Auto if cert => TlsMode::Custom,
        TlsModeRequest::Auto if inputs.public_domain.is_some() => TlsMode::Acme,
        TlsModeRequest::Auto => TlsMode::InternalCa,
    };
    match tls_mode {
        TlsMode::Acme => {
            if inputs.public_domain.is_none() {
                return Err(Refusal::new(
                    KEY_DOMAIN,
                    format!(
                        "acme mode needs {KEY_DOMAIN} and {KEY_EMAIL}, and {KEY_DOMAIN} is empty"
                    ),
                    "give the public DNS name, or choose another mode; the hub does not fall back to the internal CA",
                ));
            }
            if inputs.acme_email.is_none() {
                return Err(Refusal::new(
                    KEY_EMAIL,
                    format!(
                        "acme mode needs {KEY_DOMAIN} and {KEY_EMAIL}, and {KEY_EMAIL} is empty"
                    ),
                    "give the ACME contact address, or choose another mode; the hub does not fall back to the internal CA",
                ));
            }
        }
        TlsMode::Custom if !cert => {
            return Err(Refusal::new(
                KEY_CERT,
                format!("custom mode needs {KEY_CERT} and {KEY_KEY}, and both are empty"),
                "give both paths, or choose another mode",
            ));
        }
        TlsMode::Custom | TlsMode::InternalCa => {}
    }

    let uses = |key: &str| match tls_mode {
        TlsMode::InternalCa => false,
        TlsMode::Acme => key == KEY_DOMAIN || key == KEY_EMAIL,
        TlsMode::Custom => key == KEY_DOMAIN || key == KEY_CERT || key == KEY_KEY,
    };
    let ignored = KEYS
        .iter()
        .copied()
        .filter(|key| *key != KEY_TLS_MODE && *key != KEY_DATABASE)
        .filter(|key| !inputs.value(key).is_empty() && !uses(key))
        .collect();
    let used = |key: &str, value: &Option<String>| if uses(key) { value.clone() } else { None };
    Ok(Selection {
        tls_mode,
        domain: used(KEY_DOMAIN, &inputs.public_domain),
        email: used(KEY_EMAIL, &inputs.acme_email),
        cert_file: used(KEY_CERT, &inputs.custom_cert_file),
        key_file: used(KEY_KEY, &inputs.custom_key_file),
        database: inputs.database_backend,
        ignored,
    })
}

fn read_nonempty(path: &Path, key: &str) -> Result<Vec<u8>, Refusal> {
    let bytes = std::fs::read(path)
        .map_err(|error| io_refusal(key, &format!("cannot read {}", path.display()), &error))?;
    if bytes.is_empty() {
        return Err(Refusal::new(
            key,
            format!("{} is empty", path.display()),
            "put the PEM file there before the launch",
        ));
    }
    Ok(bytes)
}

/// Check the operator's certificate and key at selection (so a mismatch is
/// found at first boot rather than as a failed nginx start): both files exist
/// and are readable and non-empty, the certificate file holds a PEM
/// certificate, the key file a PEM private key, and the key belongs to the
/// **first** certificate of the chain. Only PKCS#8 keys (`BEGIN PRIVATE KEY`)
/// can be matched; a PKCS#1 or SEC1 key is refused with the conversion
/// command, rather than accepted unchecked.
pub fn check_custom_files(cert: &Path, key: &Path) -> Result<(), Refusal> {
    let cert_bytes = read_nonempty(cert, KEY_CERT)?;
    let certificates = rustls_pemfile::certs(&mut cert_bytes.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            Refusal::new(
                KEY_CERT,
                format!("{} is not valid PEM: {error}", cert.display()),
                "provide a PEM certificate chain",
            )
        })?;
    let Some(first) = certificates.first() else {
        return Err(Refusal::new(
            KEY_CERT,
            format!("{} holds no PEM certificate", cert.display()),
            "provide the certificate (and its chain) as PEM `BEGIN CERTIFICATE` blocks",
        ));
    };

    let key_bytes = read_nonempty(key, KEY_KEY)?;
    let private_key = rustls_pemfile::private_key(&mut key_bytes.as_slice()).map_err(|error| {
        Refusal::new(
            KEY_KEY,
            format!("{} is not valid PEM: {error}", key.display()),
            "provide an unencrypted PEM private key",
        )
    })?;
    let Some(private_key) = private_key else {
        return Err(Refusal::new(
            KEY_KEY,
            format!("{} holds no PEM private key", key.display()),
            "provide an unencrypted PEM `BEGIN PRIVATE KEY` block",
        ));
    };
    let rustls::pki_types::PrivateKeyDer::Pkcs8(pkcs8) = private_key else {
        return Err(Refusal::new(
            KEY_KEY,
            format!(
                "{} is a PKCS#1 or SEC1 key, which cannot be matched against the certificate here",
                key.display()
            ),
            "convert it: openssl pkcs8 -topk8 -nocrypt -in old.key -out new.key",
        ));
    };
    let key_pair = rcgen::KeyPair::try_from(pkcs8.secret_pkcs8_der()).map_err(|error| {
        Refusal::new(
            KEY_KEY,
            format!(
                "{} is not a supported private key (RSA, ECDSA P-256/P-384 or Ed25519): {error}",
                key.display()
            ),
            "provide an unencrypted key of a supported type",
        )
    })?;
    let (_, parsed) = x509_parser::parse_x509_certificate(first.as_ref()).map_err(|error| {
        Refusal::new(
            KEY_CERT,
            format!(
                "the first certificate of {} is not a valid X.509 certificate: {error}",
                cert.display()
            ),
            "provide a valid certificate first in the chain",
        )
    })?;
    if parsed.subject_pki.raw != key_pair.public_key_der().as_slice() {
        return Err(Refusal::new(
            KEY_KEY,
            format!(
                "the private key {} does not belong to the first certificate of {}",
                key.display(),
                cert.display()
            ),
            "put the leaf certificate first in the chain and give its own key",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// (3) The volume
// ---------------------------------------------------------------------------

/// Whether `path` is listed as a mount point in `mountinfo` text
/// (`proc_pid_mountinfo(5)`; the mount point is the fifth field, with
/// whitespace and backslash written as octal escapes).
pub fn is_mount_point(path: &Path, mountinfo: &str) -> bool {
    mountinfo.lines().any(|line| {
        line.split_whitespace()
            .nth(4)
            .is_some_and(|field| Path::new(&unescape_mountinfo(field)) == path)
    })
}

fn unescape_mountinfo(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let octal = (bytes[index] == b'\\' && index + 3 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[index + 1..index + 4]).ok())
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match octal {
            Some(byte) => {
                out.push(byte);
                index += 4;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Refuse unless `state_dir` is a mount point of its own in the mount table at
/// `mountinfo`. The appliance passes PID 1's (`/proc/1/mountinfo`): inside the
/// selection unit's own sandbox the unit's namespace bind-mounts its
/// `ReadWritePaths`, which makes any directory look like a mount point, so only
/// the manager's view tells whether the data volume is really mounted (the
/// reason the hub module's layout script uses `findmnt --task 1`).
pub fn require_mount_point(state_dir: &Path, mountinfo: &Path) -> Result<(), Refusal> {
    let key = state_dir.display().to_string();
    let resolved = state_dir
        .canonicalize()
        .map_err(|error| io_refusal(key.clone(), "the state directory is not usable", &error))?;
    let table = std::fs::read_to_string(mountinfo).map_err(|error| {
        io_refusal(
            mountinfo.display().to_string(),
            "cannot read the mount table",
            &error,
        )
    })?;
    if is_mount_point(&resolved, &table) {
        return Ok(());
    }
    Err(Refusal::new(
        key,
        "is not a mount point of its own: the persistent data volume is not mounted, and the hub must not keep its state on the root filesystem",
        "attach and mount the data volume (ah-hub-volume-mount.service), then restart ah-hub-selection.service",
    ))
}

const SQLITE_PLAIN_HEADER: &[u8; 16] = b"SQLite format 3\0";
const SQLITE_RELATIVE: &str = "db/daemon.sqlite";
const PG_VERSION_RELATIVE: &str = "postgresql/16/PG_VERSION";
/// The hub's migration tracking table (`ah_local_db::migrations`).
const MIGRATIONS_TABLE: &str = "ah_schema_migrations";

/// Whether `db/daemon.sqlite` carries **hub state**: a non-empty file that is
/// not a plain SQLite database with an empty (or absent) migration table. A
/// file without the plaintext SQLite header is the daemon's encrypted database
/// (or unreadable data), which is data either way; a plain file that cannot be
/// queried is assumed to hold state, because refusing wrongly costs an
/// operator one edit and starting an empty database beside data costs the data.
fn sqlite_holds_hub_state(path: &Path) -> Result<bool, Refusal> {
    use std::io::Read as _;
    let key = path.display().to_string();
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io_refusal(key, "cannot inspect the hub database", &error)),
    };
    if !metadata.is_file() {
        return Err(Refusal::new(
            key,
            "is not a regular file",
            "move it away or restore the volume",
        ));
    }
    if metadata.len() == 0 {
        return Ok(false);
    }
    let mut header = [0u8; 16];
    let mut file = std::fs::File::open(path)
        .map_err(|error| io_refusal(key.clone(), "cannot read the hub database", &error))?;
    if file.read_exact(&mut header).is_err() || &header != SQLITE_PLAIN_HEADER {
        return Ok(true);
    }
    let connection = match rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(_) => return Ok(true),
    };
    let has_table: Result<bool, _> = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [MIGRATIONS_TABLE],
        |row| row.get(0),
    );
    match has_table {
        Ok(false) => Ok(false),
        Ok(true) => {
            let rows: Result<bool, _> = connection.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {MIGRATIONS_TABLE})"),
                [],
                |row| row.get(0),
            );
            Ok(rows.unwrap_or(true))
        }
        Err(_) => Ok(true),
    }
}

/// Which database the data on the volume belongs to, if any. **Hub state** is
/// `postgresql/16/PG_VERSION` (a PostgreSQL cluster) or a `db/daemon.sqlite`
/// carrying state (see `sqlite_holds_hub_state`). A volume with both is a
/// PostgreSQL volume: the PostgreSQL profile keeps its per-host state in
/// `daemon.sqlite` (spec § 2), so the SQLite file does not make it a SQLite
/// volume.
pub fn volume_database(state_dir: &Path) -> Result<Option<DatabaseBackend>, Refusal> {
    if state_dir.join(PG_VERSION_RELATIVE).exists() {
        return Ok(Some(DatabaseBackend::Postgresql));
    }
    if sqlite_holds_hub_state(&state_dir.join(SQLITE_RELATIVE))? {
        return Ok(Some(DatabaseBackend::Sqlite));
    }
    Ok(None)
}

/// The "volume that already holds data" rule of § 2, for a volume with no
/// record: data of the requested database is adopted, data of the other one is
/// refused. The selector never starts an empty database next to existing data
/// and never migrates between backends.
pub fn check_volume(
    state_dir: &Path,
    requested: DatabaseBackend,
) -> Result<VolumeAdoption, Refusal> {
    match volume_database(state_dir)? {
        None => Ok(VolumeAdoption::Fresh),
        Some(found) if found == requested => Ok(VolumeAdoption::Adopted),
        Some(DatabaseBackend::Sqlite) => Err(Refusal::new(
            KEY_DATABASE,
            format!(
                "the volume holds hub state in {SQLITE_RELATIVE}, but PostgreSQL is requested; the hub never starts an empty database next to existing data and never migrates between backends"
            ),
            "set AH_DATABASE_BACKEND=sqlite (or leave it empty) to keep the data, or attach an empty volume",
        )),
        Some(DatabaseBackend::Postgresql) => Err(Refusal::new(
            KEY_DATABASE,
            format!(
                "the volume holds a PostgreSQL cluster ({PG_VERSION_RELATIVE}), but SQLite is requested; the hub never starts an empty database next to existing data and never migrates between backends"
            ),
            "set AH_DATABASE_BACKEND=postgresql to keep the data, or attach an empty volume",
        )),
    }
}

/// The volume rule for one replica of a hub on an external PostgreSQL
/// (`specs/CLI/server.md` § "ah server hub-select", "A hub replica's volume";
/// FHA-M8 G7). The selection decides that the volume is a replica's, not the
/// files on it: the replica's `db/daemon.sqlite` is its per-host file (the
/// recorder database and keying, until FHA-M4 leaves the state directory
/// read-only), not SQLite hub data, so it never refuses the PostgreSQL choice.
/// Only a local cluster counts as data of the chosen database.
pub fn check_replica_volume(state_dir: &Path) -> VolumeAdoption {
    if state_dir.join(PG_VERSION_RELATIVE).exists() {
        VolumeAdoption::Adopted
    } else {
        VolumeAdoption::Fresh
    }
}

// ---------------------------------------------------------------------------
// (4) The record
// ---------------------------------------------------------------------------

fn record_refusal(problem: impl Into<String>) -> Refusal {
    Refusal::new(RECORD_FILE, problem, RECORD_REMEDY)
}

impl RecordInput {
    fn from_inputs(inputs: &LauncherInputs) -> Self {
        RecordInput {
            tls_mode: inputs.value(KEY_TLS_MODE),
            public_domain: inputs.value(KEY_DOMAIN),
            acme_email: inputs.value(KEY_EMAIL),
            custom_cert_file: inputs.value(KEY_CERT),
            custom_key_file: inputs.value(KEY_KEY),
            database_backend: inputs.value(KEY_DATABASE),
        }
    }

    fn value(&self, key: &str) -> &str {
        match key {
            KEY_TLS_MODE => &self.tls_mode,
            KEY_DOMAIN => &self.public_domain,
            KEY_EMAIL => &self.acme_email,
            KEY_CERT => &self.custom_cert_file,
            KEY_KEY => &self.custom_key_file,
            KEY_DATABASE => &self.database_backend,
            other => unreachable!("not a selection key: {other}"),
        }
    }
}

impl Record {
    /// The record of a successful selection. `now` is an RFC 3339 time.
    pub fn new(
        selection: &Selection,
        inputs: &LauncherInputs,
        source: RecordSource,
        now: &str,
    ) -> Record {
        Record {
            schema_version: RECORD_SCHEMA_VERSION,
            recorded_at: now.to_string(),
            source,
            tls_mode: selection.tls_mode,
            domain: selection.domain.clone(),
            email: selection.email.clone(),
            custom_cert_file: selection.cert_file.clone(),
            custom_key_file: selection.key_file.clone(),
            database: selection.database,
            ignored: selection.ignored.iter().map(|key| key.to_string()).collect(),
            input_digest: inputs.digest(),
            input: RecordInput::from_inputs(inputs),
        }
    }

    pub fn to_toml(&self) -> Result<String, Refusal> {
        toml::to_string(self)
            .map_err(|error| record_refusal(format!("cannot be serialised: {error}")))
    }

    /// Parse and validate a record. A text that is not TOML of the record's
    /// schema, an unknown schema version, an unknown field, a value outside §
    /// 1, a mode that lacks what it needs, or an input whose digest does not
    /// match is unusable.
    pub fn parse(text: &str) -> Result<Record, Refusal> {
        let record: Record = toml::from_str(text)
            .map_err(|error| record_refusal(format!("cannot be parsed: {}", error.message())))?;
        if record.schema_version != RECORD_SCHEMA_VERSION {
            return Err(record_refusal(format!(
                "has schema version {}, this build reads version {RECORD_SCHEMA_VERSION}",
                record.schema_version
            )));
        }
        if record.recorded_at.is_empty() {
            return Err(record_refusal("has an empty recorded_at"));
        }
        let values: BTreeMap<&str, String> =
            KEYS.iter().map(|key| (*key, record.input.value(key).to_string())).collect();
        let inputs = inputs_from_values(&values).map_err(|refusal| {
            record_refusal(format!(
                "holds an input outside the contract: {}",
                refusal.problem
            ))
        })?;
        if inputs.digest() != record.input_digest {
            return Err(record_refusal("input_digest does not match its input"));
        }
        for (key, value, check) in [
            (
                KEY_DOMAIN,
                &record.domain,
                check_domain as fn(&str) -> Result<(), String>,
            ),
            (KEY_EMAIL, &record.email, check_email),
            (KEY_CERT, &record.custom_cert_file, check_path),
            (KEY_KEY, &record.custom_key_file, check_path),
        ] {
            if let Some(problem) = value.as_deref().and_then(|value| check(value).err()) {
                return Err(record_refusal(format!(
                    "holds a {key} outside the contract: {problem}"
                )));
            }
        }
        let needs: &[(&str, bool)] = match record.tls_mode {
            TlsMode::InternalCa => &[],
            TlsMode::Acme => &[
                (KEY_DOMAIN, record.domain.is_some()),
                (KEY_EMAIL, record.email.is_some()),
            ],
            TlsMode::Custom => &[
                (KEY_CERT, record.custom_cert_file.is_some()),
                (KEY_KEY, record.custom_key_file.is_some()),
            ],
        };
        if let Some((key, _)) = needs.iter().find(|(_, present)| !present) {
            return Err(record_refusal(format!(
                "records tls mode {} without {key}",
                record.tls_mode.as_str()
            )));
        }
        if let Some(unknown) = record.ignored.iter().find(|key| !KEYS.contains(&key.as_str())) {
            return Err(record_refusal(format!(
                "lists {unknown:?}, which is not a selection key, as ignored"
            )));
        }
        Ok(record)
    }
}

fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECORD_FILE)
}

/// Read the record under `state_dir`: `None` when there is none, a refusal
/// when it exists and cannot be read, parsed or validated (never "no record":
/// an unusable record must not be replaced by a new selection).
pub fn read_record(state_dir: &Path) -> Result<Option<Record>, Refusal> {
    let path = record_path(state_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => Record::parse(&text).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(record_refusal(format!("cannot be read: {error}"))),
    }
}

/// Write the record: a temporary file in the same directory (mode `0600`),
/// `fsync`, rename, `fsync` of the directory, so a crash leaves either no
/// record or a complete one. A `config/` directory that does not exist is
/// created with mode `0700`; an existing one keeps its mode. With `owner`
/// (uid, gid) the file (and a directory created here) is handed to the hub's
/// account. An existing record is never replaced: that is the operator's
/// explicit action.
pub fn write_record(
    state_dir: &Path,
    record: &Record,
    owner: Option<(u32, u32)>,
) -> Result<(), Refusal> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    let path = record_path(state_dir);
    let dir = path.parent().expect("the record path has a parent");
    let fail = |what: &str, error: std::io::Error| io_refusal(RECORD_FILE, what, &error);
    if std::fs::symlink_metadata(&path).is_ok() {
        return Err(record_refusal(
            "already exists and is never replaced by the selector",
        ));
    }
    let text = record.to_toml()?;
    if !dir.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|e| fail("cannot create config/", e))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| fail("cannot set the mode of config/", e))?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(dir, Some(uid), Some(gid))
                .map_err(|e| fail("cannot chown config/", e))?;
        }
    }
    let temporary = dir.join(format!(".hub-selection.toml.tmp-{}", std::process::id()));
    let write = || -> Result<(), Refusal> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|e| fail("cannot create the temporary record", e))?;
        file.write_all(text.as_bytes())
            .map_err(|e| fail("cannot write the record", e))?;
        file.sync_all().map_err(|e| fail("cannot sync the record", e))?;
        if let Some((uid, gid)) = owner {
            std::os::unix::fs::chown(&temporary, Some(uid), Some(gid))
                .map_err(|e| fail("cannot chown the record", e))?;
        }
        std::fs::rename(&temporary, &path)
            .map_err(|e| fail("cannot rename the record into place", e))?;
        std::fs::File::open(dir)
            .and_then(|handle| handle.sync_all())
            .map_err(|e| fail("cannot sync config/", e))
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

// ---------------------------------------------------------------------------
// (4b) Changing the choice on purpose: `ah server hub-select --reset`
// ---------------------------------------------------------------------------

/// What [`reset_selection`] needs from outside.
#[derive(Debug, Clone)]
pub struct ResetOptions {
    /// The hub state directory (the data volume); the record is under it.
    pub state_dir: PathBuf,
    /// The mount table the volume check reads (as in [`SelectOptions`]).
    pub mountinfo: PathBuf,
    /// The hub's PID file (`<state dir>/server.pid` on the appliance), which
    /// says whether the hub runs.
    pub pid_file: PathBuf,
}

/// What [`reset_selection`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetOutcome {
    /// The record's path.
    pub path: PathBuf,
    /// Whether a record existed and was removed (`false`: nothing to do).
    pub removed: bool,
    /// The choice that was removed, when the record could still be read; a
    /// record that is unusable (the reason to reset it) has none.
    pub previous: Option<Record>,
}

/// Remove the record so that the next boot (or a restart of the selection
/// unit) selects again under § 2 of the spec (§ 5, "Changing the choice on
/// purpose"). The command is for a stopped hub: it refuses when the hub's PID
/// file names a live process, and when that file cannot be read at all (it
/// could not be shown that the hub is stopped).
///
/// Only the record goes. The launcher file, the data and certificates on the
/// volume and the tmpfs outputs of this boot are not touched, so a refusal of
/// the next selection (data of another database, § 2) leaves the volume as it
/// was and the database is never migrated by this path. A record that cannot
/// be parsed is removed too: this is the remedy its refusal names. With no
/// record the call succeeds and changes nothing.
pub fn reset_selection(options: &ResetOptions) -> Result<ResetOutcome, Refusal> {
    require_mount_point(&options.state_dir, &options.mountinfo)?;
    require_hub_stopped(&options.pid_file)?;

    let path = record_path(&options.state_dir);
    // Best effort: the summary is for the operator's log, the removal does not
    // depend on the record being readable.
    let previous = read_record(&options.state_dir).ok().flatten();
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ResetOutcome {
                path,
                removed: false,
                previous: None,
            });
        }
        Err(error) => {
            return Err(Refusal::new(
                RECORD_FILE,
                format!("cannot remove {}: {error}", path.display()),
                "fix the path or its permissions, then run `ah server hub-select --reset` again",
            ));
        }
    }
    // Make the removal durable: after a crash the old choice must not return.
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir).and_then(|handle| handle.sync_all()).map_err(|error| {
            Refusal::new(
                RECORD_FILE,
                format!("cannot sync {}: {error}", dir.display()),
                "check the volume, then run `ah server hub-select --reset` again",
            )
        })?;
    }
    Ok(ResetOutcome {
        path,
        removed: true,
        previous,
    })
}

/// Refuse while the process named by `pid_file` is alive, or when the file
/// exists and cannot be read or parsed. An absent file, or one naming a dead
/// process (a hub that was killed), means the hub is stopped.
fn require_hub_stopped(pid_file: &Path) -> Result<(), Refusal> {
    let key = pid_file.display().to_string();
    match ah_server::pidfile::read_pid_file_opt(pid_file) {
        Ok(None) => Ok(()),
        Ok(Some(contents)) if ah_server::pidfile::is_pid_alive(contents.pid) => Err(Refusal::new(
            key,
            format!("the hub is running (PID {})", contents.pid),
            "stop it first (`systemctl stop ah-fleet-hub`), then run `ah server hub-select --reset` again",
        )),
        Ok(Some(_)) => Ok(()),
        Err(error) => Err(Refusal::new(
            key,
            format!("cannot tell whether the hub is running: {error:#}"),
            "stop the hub and remove this file if it is stale, then run `ah server hub-select --reset` again",
        )),
    }
}

/// The path of the record under `state_dir`, for callers that report it.
pub fn record_file(state_dir: &Path) -> PathBuf {
    record_path(state_dir)
}

// ---------------------------------------------------------------------------
// (5) Drift
// ---------------------------------------------------------------------------

/// Compare the current launcher file (as read now) with the record. A file
/// that cannot be read or parsed is drift too ([`Drift::Invalid`]), never a
/// refusal: § 5 ignores an invalid file after the first boot and logs it.
pub fn detect_drift(record: &Record, current: &Result<LauncherInputs, Refusal>) -> Drift {
    match current {
        Err(refusal) => Drift::Invalid(format!("{}: {}", refusal.key, refusal.problem)),
        Ok(inputs) if inputs.digest() == record.input_digest => Drift::None,
        Ok(inputs) => Drift::Changed(
            KEYS.iter()
                .copied()
                .filter(|key| inputs.value(key) != record.input.value(key))
                .collect(),
        ),
    }
}

// ---------------------------------------------------------------------------
// (6) The runtime outputs
// ---------------------------------------------------------------------------

/// Replace `<run_dir>/selection/` with exactly `files` (name, content): built
/// beside it and renamed over it, so a reader never sees a half-written set
/// and a marker of an earlier selection in this boot never survives. Every
/// file is `0644` and the directory `0755`: nothing in it is secret.
fn publish_selection_dir(run_dir: &Path, files: &[(&str, String)]) -> Result<(), Refusal> {
    use std::os::unix::fs::PermissionsExt as _;
    let key = run_dir.join(SELECTION_DIR).display().to_string();
    let fail = |what: &str, error: std::io::Error| io_refusal(key.clone(), what, &error);
    let target = run_dir.join(SELECTION_DIR);
    let staging = run_dir.join(format!("{SELECTION_DIR}.new"));
    std::fs::create_dir_all(run_dir).map_err(|e| fail("cannot create the runtime directory", e))?;
    match std::fs::remove_dir_all(&staging) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(fail("cannot clear the staging directory", error)),
    }
    std::fs::create_dir(&staging).map_err(|e| fail("cannot create the staging directory", e))?;
    let mode = |path: &Path, bits: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits))
    };
    mode(&staging, 0o755).map_err(|e| fail("cannot set the staging mode", e))?;
    for (name, content) in files {
        let path = staging.join(name);
        std::fs::write(&path, content).map_err(|e| fail(&format!("cannot write {name}"), e))?;
        mode(&path, 0o644).map_err(|e| fail(&format!("cannot set the mode of {name}"), e))?;
    }
    match std::fs::remove_dir_all(&target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(fail("cannot remove the previous outputs", error)),
    }
    std::fs::rename(&staging, &target).map_err(|e| fail("cannot publish the outputs", e))
}

/// One line of free text for a marker or env file: no newline can split it.
fn one_line(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// Write the tmpfs side of the choice, under `<run_dir>/selection/`; the
/// schema (consumed by the gating of the later stages' units):
///
/// | file | content |
/// | --- | --- |
/// | `tls-internal-ca`, `tls-acme` or `tls-custom` | empty marker; exactly one |
/// | `db-sqlite` or `db-postgresql` | empty marker; exactly one |
/// | `hub.env` | the hub's `EnvironmentFile=`: `AH_HUB_POSTGRES_URL=<url>` for postgresql, and `AH_DAEMON_ALLOWED_HOSTS=<domain>` when a domain is selected (the hub answers the host it is reached under; specs/REST-Service/API.md § Security and Tenancy); empty when neither |
/// | `selection.env` | `AH_SELECTED_TLS_MODE`, `AH_SELECTED_DATABASE`, `AH_SELECTED_DOMAIN`, `AH_SELECTED_ACME_EMAIL`, `AH_SELECTED_CUSTOM_CERT_FILE`, `AH_SELECTED_CUSTOM_KEY_FILE` (empty when not used; values are restricted to safe characters by § 1) |
/// | `domain` | the domain, one line (empty line when none) |
/// | `drift` | only when the env file differs from the record: `changed KEY...` or `invalid <message>` |
/// | `refusal` | only after a refusal, and then the only file (see [`write_refusal_marker`]) |
///
/// A directory of an earlier selection is replaced as a whole.
pub fn write_runtime_outputs(
    run_dir: &Path,
    record: &Record,
    postgres_url: Option<&str>,
    drift: &Drift,
) -> Result<(), Refusal> {
    let hub_env = match record.database {
        DatabaseBackend::Sqlite => String::new(),
        DatabaseBackend::Postgresql => {
            let url = postgres_url.filter(|url| {
                !url.is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
            });
            let Some(url) = url else {
                return Err(Refusal::new(
                    "--postgres-url",
                    "PostgreSQL is selected but no usable connection URL was given (empty, or containing whitespace)",
                    "pass the URL the hub module uses for its local PostgreSQL socket",
                ));
            };
            format!("AH_HUB_POSTGRES_URL={url}\n")
        }
    };
    // The hub answers the public domain browsers and clients reach it under:
    // its listeners refuse any other name (SEC-858; specs/REST-Service/API.md
    // § Security and Tenancy, Host).
    let hub_env = match record.domain.as_deref().filter(|domain| !domain.is_empty()) {
        Some(domain) => format!("{hub_env}AH_DAEMON_ALLOWED_HOSTS={domain}\n"),
        None => hub_env,
    };
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    let selection_env = format!(
        "AH_SELECTED_TLS_MODE={}\nAH_SELECTED_DATABASE={}\nAH_SELECTED_DOMAIN={}\nAH_SELECTED_ACME_EMAIL={}\n\
         AH_SELECTED_CUSTOM_CERT_FILE={}\nAH_SELECTED_CUSTOM_KEY_FILE={}\n",
        record.tls_mode.as_str(),
        record.database.as_str(),
        text(&record.domain),
        text(&record.email),
        text(&record.custom_cert_file),
        text(&record.custom_key_file),
    );
    let mut files: Vec<(&str, String)> = vec![
        (
            match record.tls_mode {
                TlsMode::InternalCa => "tls-internal-ca",
                TlsMode::Acme => "tls-acme",
                TlsMode::Custom => "tls-custom",
            },
            String::new(),
        ),
        (
            match record.database {
                DatabaseBackend::Sqlite => "db-sqlite",
                DatabaseBackend::Postgresql => "db-postgresql",
            },
            String::new(),
        ),
        ("hub.env", hub_env),
        ("selection.env", selection_env),
        ("domain", format!("{}\n", text(&record.domain))),
    ];
    match drift {
        Drift::None => {}
        Drift::Changed(keys) => files.push(("drift", format!("changed {}\n", keys.join(" ")))),
        Drift::Invalid(message) => {
            files.push(("drift", format!("invalid {}\n", one_line(message))))
        }
    }
    publish_selection_dir(run_dir, &files)
}

/// After a refusal: replace every output with the single file `refusal`, the
/// message (so `ah server status` can print it). No marker of a choice is left,
/// which is what keeps the gated units from starting.
pub fn write_refusal_marker(run_dir: &Path, refusal: &Refusal) -> Result<(), Refusal> {
    publish_selection_dir(
        run_dir,
        &[("refusal", format!("{}\n", one_line(&refusal.to_string())))],
    )
}

// ---------------------------------------------------------------------------
// (7) The whole selection
// ---------------------------------------------------------------------------

fn read_tls_env(path: &Path) -> Result<(), Refusal> {
    match std::fs::read_to_string(path) {
        Ok(text) => check_tls_sans_env(&text),
        // Not every launch has addresses to cover (the file is the internal CA's
        // business), so an absent file is not a selection problem.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_refusal(
            KEY_SANS,
            &format!("cannot read {}", path.display()),
            &error,
        )),
    }
}

/// The instance's total memory in MiB, from `MemTotal` of a meminfo file.
fn memory_total_mib(meminfo: &Path) -> Result<u64, String> {
    let text = std::fs::read_to_string(meminfo)
        .map_err(|error| format!("cannot read {}: {error}", meminfo.display()))?;
    text.lines()
        .find_map(|line| {
            let rest = line.strip_prefix("MemTotal:")?;
            let kib: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
            Some(kib / 1024)
        })
        .ok_or_else(|| format!("{} has no parsable MemTotal line", meminfo.display()))
}

fn memory_refusal(have: Result<u64, String>, min_mib: u64) -> Option<String> {
    match have {
        Ok(mib) if mib >= min_mib => None,
        Ok(mib) => Some(format!(
            "PostgreSQL needs an instance with at least 8 GiB of memory (this selection requires {min_mib} MiB of MemTotal), and this instance has {mib} MiB"
        )),
        Err(problem) => Some(format!(
            "PostgreSQL needs an instance with at least 8 GiB of memory and the instance's MemTotal is unknown ({problem})"
        )),
    }
}

/// Refuse PostgreSQL on an instance below the memory minimum (spec § Runtime
/// Selection §2 and §6; decision K, approved 2026-11-26 by operator, relayed
/// by fm-mgr). Only a NEW selection is refused: a recorded choice is
/// authoritative and a hub that serves owners is not taken down because its
/// instance was resized (the caller warns instead).
fn check_memory(database: DatabaseBackend, options: &SelectOptions) -> Result<(), Refusal> {
    if database != DatabaseBackend::Postgresql || options.postgres_min_memory_mib == 0 {
        return Ok(());
    }
    match memory_refusal(
        memory_total_mib(&options.meminfo),
        options.postgres_min_memory_mib,
    ) {
        None => Ok(()),
        Some(problem) => Err(Refusal::new(
            KEY_DATABASE,
            problem,
            "use AH_DATABASE_BACKEND=sqlite, or launch a larger instance (8 GiB or more)",
        )),
    }
}

fn require_postgres_url(
    record_database: DatabaseBackend,
    url: Option<&str>,
) -> Result<(), Refusal> {
    if record_database == DatabaseBackend::Postgresql && url.is_none() {
        return Err(Refusal::new(
            "--postgres-url",
            "PostgreSQL is selected but no connection URL was given",
            "pass the URL the hub module uses for its local PostgreSQL socket",
        ));
    }
    Ok(())
}

fn select_inner(options: &SelectOptions) -> Result<Outcome, Refusal> {
    require_mount_point(&options.state_dir, &options.mountinfo)?;

    if let Some(record) = read_record(&options.state_dir)? {
        // A recorded choice is authoritative: the launcher file is only
        // compared with it, never resolved again.
        require_postgres_url(record.database, options.postgres_url.as_deref())?;
        let current = read_launcher_env(&options.launcher_env);
        let drift = detect_drift(&record, &current);
        let mut warnings = Vec::new();
        let in_force = format!(
            "the recorded choice stays in force ({} and {}); to change it on purpose, stop the hub and run `ah server hub-select --reset` (it removes {}; the database is never migrated, and data of another database refuses the new choice)",
            record.tls_mode.as_str(),
            record.database.as_str(),
            record_path(&options.state_dir).display()
        );
        if record.database == DatabaseBackend::Postgresql && options.postgres_min_memory_mib != 0 {
            if let Some(problem) = memory_refusal(
                memory_total_mib(&options.meminfo),
                options.postgres_min_memory_mib,
            ) {
                warnings.push(format!(
                    "{problem}; the recorded choice stays in force and the hub keeps running"
                ));
            }
        }
        match &drift {
            Drift::None => {}
            Drift::Changed(keys) => warnings.push(format!(
                "{} differs from the recorded selection in {}; the file is ignored and {in_force}",
                options.launcher_env.display(),
                keys.join(", ")
            )),
            Drift::Invalid(message) => warnings.push(format!(
                "{} is ignored ({message}); {in_force}",
                options.launcher_env.display()
            )),
        }
        if let Err(refusal) = read_tls_env(&options.tls_env) {
            warnings.push(format!(
                "{} is ignored by the selection: {refusal}",
                options.tls_env.display()
            ));
        }
        write_runtime_outputs(
            &options.runtime_dir,
            &record,
            options.postgres_url.as_deref(),
            &drift,
        )?;
        return Ok(Outcome {
            record,
            recorded_now: false,
            drift,
            warnings,
        });
    }

    let inputs = read_launcher_env(&options.launcher_env)?;
    read_tls_env(&options.tls_env)?;
    let selection = resolve(&inputs)?;
    if selection.tls_mode == TlsMode::Custom {
        let (Some(cert), Some(key)) = (&selection.cert_file, &selection.key_file) else {
            unreachable!("resolve() guarantees both files in custom mode");
        };
        check_custom_files(Path::new(cert), Path::new(key))?;
    }
    let replica_volume = options.coordination_db_claimed
        && options.postgres_url.is_some()
        && selection.database == DatabaseBackend::Postgresql;
    let adoption = if replica_volume {
        check_replica_volume(&options.state_dir)
    } else {
        check_volume(&options.state_dir, selection.database)?
    };
    check_memory(selection.database, options)?;
    require_postgres_url(selection.database, options.postgres_url.as_deref())?;
    let source = match adoption {
        VolumeAdoption::Fresh => RecordSource::LauncherDocument,
        VolumeAdoption::Adopted => RecordSource::AdoptedVolume,
    };
    let record = Record::new(&selection, &inputs, source, &options.now);
    let warnings = selection
        .ignored
        .iter()
        .map(|key| {
            format!(
                "{key} is ignored: it does not belong to tls mode {}",
                record.tls_mode.as_str()
            )
        })
        .collect();
    // The record is the last step: a crash before it leaves no record, and the
    // next boot selects again.
    write_runtime_outputs(
        &options.runtime_dir,
        &record,
        options.postgres_url.as_deref(),
        &Drift::None,
    )?;
    write_record(&options.state_dir, &record, options.owner)?;
    Ok(Outcome {
        record,
        recorded_now: true,
        drift: Drift::None,
        warnings,
    })
}

/// The selection unit's whole job, once per boot: check the volume; apply the
/// record when there is one (reporting drift of the launcher file, never
/// failing on it); otherwise resolve the launcher file, check the custom files
/// and the volume's data, write the runtime outputs and, last, the record.
/// Every refusal replaces the runtime outputs with the refusal marker (so no
/// gated unit finds a marker of a choice), writes nothing else, and is
/// returned; a failure to write the marker does not hide the refusal.
pub fn run_selection(options: &SelectOptions) -> Result<Outcome, Refusal> {
    let result = select_inner(options);
    if let Err(refusal) = &result {
        // Best effort: the refusal itself is what the caller reports.
        let _ = write_refusal_marker(&options.runtime_dir, refusal);
    }
    result
}

#[cfg(test)]
#[path = "hub_selection_tests.rs"]
mod tests;
