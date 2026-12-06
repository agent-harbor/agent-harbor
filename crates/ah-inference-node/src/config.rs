// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The node's configuration file (Inference-Node.md § Configuration).
//!
//! ```toml
//! [inference-node]
//! listen = "0.0.0.0"
//! port = 8769
//! api-key-file = "/run/secrets/inference-node-key"
//! models-dir = "/var/lib/ah-inference/models"
//! catalog = "builtin"            # or a path to a catalog file
//! mirror = "https://mirror.example/models"   # optional, content-addressed
//!
//! [[inference-node.engine]]
//! capability = "llm"
//! engine = "llama-cpp"
//! model = "qwen3.6-35b-a3b-q4"
//! alias = "local-default"
//! port = 8080
//! gpus = [0, 1]
//! gpu-memory-budget-mib = 23500
//! cpu-weight = 1024
//! nice = 0
//! args = { context-per-slot = 262144, slots = 8 }
//! ```
//!
//! Unknown keys are refused, so a misspelt key fails loudly instead of being
//! silently ignored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::catalog::{Capability, Catalog, CatalogError, ModelEntry};

/// The control API's default port (Inference-Node.md § Components).
pub const DEFAULT_CONTROL_PORT: u16 = 8769;

/// Where model files live when the configuration does not say.
pub const DEFAULT_MODELS_DIR: &str = "/var/lib/ah-inference/models";

/// The whole configuration file.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(rename = "inference-node")]
    pub node: NodeConfig,
}

/// Whether the node serves internal-only traffic or public / multi-tenant
/// customer traffic (Inference-Node.md IN-AREQ13).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExposureMode {
    /// Internal / operator-owned workloads only (default).
    #[default]
    Internal,
    /// Public / multi-tenant SaaS hosting; any model with
    /// `public_hosting_requires_license = true` requires an active, verified
    /// commercial license attestation before its engine may start.
    Public,
}

impl ExposureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExposureMode::Internal => "internal",
            ExposureMode::Public => "public",
        }
    }
}

/// A commercial license attestation enabling public / multi-tenant hosting
/// for a license-gated catalog model (Inference-Node.md IN-AREQ13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommercialLicenseRecord {
    /// The catalog `id` of the licensed model (e.g. `"drama-3-int4"`).
    #[serde(alias = "model-id")]
    pub model_id: String,
    /// Reference identifier of the executed commercial license agreement.
    #[serde(alias = "agreement-ref")]
    pub agreement_ref: String,
    /// Legal entity named as licensee on the agreement.
    pub licensee: String,
    /// Expiration timestamp (RFC-3339 timestamp or `YYYY-MM-DD` UTC date).
    #[serde(alias = "expires-at")]
    pub expires_at: String,
    /// Path to a readable, non-empty vaulted commercial license artifact on disk.
    #[serde(alias = "license-file")]
    pub license_file: PathBuf,
}

/// Result of evaluating the fail-closed commercial license gate for a model
/// under a node's [`ExposureMode`] (Inference-Node.md IN-AREQ13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseGateVerdict {
    /// Model is permitted for both internal and public / multi-tenant hosting
    /// (either its license does not require a commercial agreement, or a valid
    /// non-expired commercial license attestation is present).
    Allowed,
    /// Model requires a commercial license for public hosting, but the node is
    /// in `exposure = "internal"` mode: the engine may run locally while
    /// advertising `public_hosting_allowed = false` in `GET /v1/node`.
    InternalOnly { reason: String },
    /// Node is in `exposure = "public"` mode and the model lacks a valid,
    /// non-expired commercial license attestation with a readable non-empty
    /// `license_file`: the engine must NOT start (`state = "license-required"`).
    Blocked { reason: String },
}

impl LicenseGateVerdict {
    /// Whether Hub / platform routers may route public / multi-tenant customer
    /// traffic to this model (`GET /v1/node` `public_hosting_allowed`).
    pub fn public_hosting_allowed(&self) -> bool {
        matches!(self, LicenseGateVerdict::Allowed)
    }

    /// Whether this node is allowed to start the engine for this model.
    pub fn may_start(&self) -> bool {
        !matches!(self, LicenseGateVerdict::Blocked { .. })
    }
}

/// Parses an RFC-3339 timestamp or `YYYY-MM-DD` UTC date into `DateTime<Utc>`.
/// A bare date is interpreted as the end of that UTC day (`23:59:59Z`).
pub fn parse_expires_at(raw: &str) -> Result<DateTime<Utc>, String> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let end_of_day = NaiveTime::from_hms_opt(23, 59, 59).expect("valid time");
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(
            date.and_time(end_of_day),
            Utc,
        ));
    }
    Err(format!(
        "expires_at {raw:?} must be an RFC-3339 timestamp or YYYY-MM-DD date"
    ))
}

/// The `[inference-node]` table.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct NodeConfig {
    /// The address the control API (and, by default, every engine) listens on.
    #[serde(default = "default_listen")]
    pub listen: String,
    /// The control API's port.
    #[serde(default = "default_port")]
    pub port: u16,
    /// Exposure posture for the commercial license gate (IN-AREQ13):
    /// `"internal"` (default) or `"public"`.
    #[serde(default)]
    pub exposure: ExposureMode,
    /// The file that holds the bearer key (IN-AREQ9). Required whenever
    /// `listen` is not a loopback address; checked by [`NodeConfig::validate`].
    #[serde(default)]
    pub api_key_file: Option<PathBuf>,
    /// Where model files are kept (IN-AREQ3).
    #[serde(default = "default_models_dir")]
    pub models_dir: PathBuf,
    /// `"builtin"`, or the path of a catalog file.
    #[serde(default = "default_catalog")]
    pub catalog: String,
    /// A content-addressed mirror: a file with sha256 `h` is fetched from
    /// `<mirror>/<h>` instead of its catalog URL. Its digest is verified the
    /// same way.
    #[serde(default)]
    pub mirror: Option<Url>,
    /// Re-hash every model file before its engine starts (IN-AREQ2). Off
    /// only for hosts that accept the cheaper size-and-marker check.
    #[serde(default = "default_true")]
    pub verify_on_start: bool,
    /// Pull an absent model before its engine starts (IN-AREQ3).
    #[serde(default = "default_true")]
    pub pull_on_start: bool,
    /// The foreign GPU memory (MiB) an engine tolerates on its cards when
    /// it names no budget of its own: the fleet's llm-serve preflight value.
    #[serde(default = "default_foreign_gpu_mib")]
    pub default_foreign_gpu_mib: u64,
    /// The program each engine kind runs (`llama-cpp`, `voice-talker`,
    /// `speaches`, `kokoro`, `vllm`, `sglang`, `vllm-omni`, `sglang-omni`),
    /// when it is not the default found on `PATH`.
    #[serde(default)]
    pub programs: BTreeMap<String, PathBuf>,
    /// Commercial license attestations for models with
    /// `public_hosting_requires_license = true` (IN-AREQ13).
    #[serde(default, alias = "commercial_licenses", alias = "commercial-license")]
    pub commercial_licenses: Vec<CommercialLicenseRecord>,
    /// The engines this node runs.
    #[serde(default, rename = "engine")]
    pub engines: Vec<EngineConfig>,
}

/// One `[[inference-node.engine]]` entry.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct EngineConfig {
    /// The engine's name in status and on the command line; defaults to its
    /// capability. Names must be unique.
    #[serde(default)]
    pub name: Option<String>,
    /// What this engine serves.
    pub capability: Capability,
    /// Which engine serves it; must match the model's catalog `engine`.
    pub engine: String,
    /// The catalog id of the model it loads.
    pub model: String,
    /// More catalog models the same engine serves on the same port, for an
    /// engine that loads a model per request (Speaches: clients name the
    /// Whisper model in each request). Each is pulled, verified and leased
    /// like `model`; only `model` is warmed up.
    #[serde(default)]
    pub extra_models: Vec<String>,
    /// The name clients use for the model (an LLM's `--alias`).
    #[serde(default)]
    pub alias: Option<String>,
    /// The port the engine listens on.
    pub port: u16,
    /// The GPUs this engine may use (IN-AREQ7). Empty means CPU only.
    #[serde(default)]
    pub gpus: Vec<u32>,
    /// The most foreign memory (MiB) its GPUs may hold when it starts.
    #[serde(default)]
    pub gpu_memory_budget_mib: Option<u64>,
    /// The cgroup CPU weight (IN-AREQ8); 1..=10000, as systemd's CPUWeight=.
    #[serde(default = "default_cpu_weight")]
    pub cpu_weight: u32,
    /// The nice value (IN-AREQ8); -20..=19.
    #[serde(default)]
    pub nice: i32,
    /// Engine-specific arguments, passed through to the engine's launcher.
    #[serde(default)]
    pub args: BTreeMap<String, toml::Value>,
}

/// Why a configuration was refused.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read the configuration {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the configuration is not valid: {0}")]
    Parse(#[from] toml::de::Error),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error("{0}")]
    Invalid(String),
}

fn default_listen() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    DEFAULT_CONTROL_PORT
}
fn default_models_dir() -> PathBuf {
    PathBuf::from(DEFAULT_MODELS_DIR)
}
fn default_catalog() -> String {
    "builtin".into()
}
fn default_true() -> bool {
    true
}
fn default_cpu_weight() -> u32 {
    1024
}
fn default_foreign_gpu_mib() -> u64 {
    2048
}

impl ConfigFile {
    /// Reads, parses and validates a configuration file against its catalog.
    pub fn load(path: &Path) -> Result<(Self, Catalog), ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let file: ConfigFile = toml::from_str(&text)?;
        // A relative catalog path is relative to the configuration file.
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let catalog = file.node.load_catalog(base)?;
        file.node.validate(&catalog)?;
        Ok((file, catalog))
    }
}

impl NodeConfig {
    /// Loads the catalog this configuration names.
    pub fn load_catalog(&self, base: &Path) -> Result<Catalog, CatalogError> {
        if self.catalog == "builtin" {
            Catalog::builtin()
        } else {
            Catalog::load(&base.join(&self.catalog))
        }
    }

    /// Whether the control API listens on a loopback address only.
    pub fn is_loopback_only(&self) -> bool {
        match self.listen.parse::<std::net::IpAddr>() {
            Ok(ip) => ip.is_loopback(),
            Err(_) => self.listen == "localhost",
        }
    }

    /// Checks everything that can be checked without starting anything.
    pub fn validate(&self, catalog: &Catalog) -> Result<(), ConfigError> {
        let invalid = |m: String| Err(ConfigError::Invalid(m));
        if self.listen.parse::<std::net::IpAddr>().is_err() && self.listen != "localhost" {
            return invalid(format!("listen = {:?} is not an IP address", self.listen));
        }
        if !self.is_loopback_only() && self.api_key_file.is_none() {
            return invalid(format!(
                "listen = {:?} is reachable from the network, so api-key-file is required (IN-AREQ9)",
                self.listen
            ));
        }
        for rec in &self.commercial_licenses {
            if rec.model_id.trim().is_empty() {
                return invalid("commercial_licenses: model_id must not be empty".into());
            }
            if rec.agreement_ref.trim().is_empty() {
                return invalid(format!(
                    "commercial_licenses[{:?}]: agreement_ref must not be empty",
                    rec.model_id
                ));
            }
            if rec.licensee.trim().is_empty() {
                return invalid(format!(
                    "commercial_licenses[{:?}]: licensee must not be empty",
                    rec.model_id
                ));
            }
            parse_expires_at(&rec.expires_at).map_err(|reason| {
                ConfigError::Invalid(format!("commercial_licenses[{:?}]: {reason}", rec.model_id))
            })?;
            if rec.license_file.as_os_str().is_empty() {
                return invalid(format!(
                    "commercial_licenses[{:?}]: license_file must not be empty",
                    rec.model_id
                ));
            }
        }
        let mut ports = BTreeMap::new();
        ports.insert(self.port, "the control API".to_string());
        let mut names = std::collections::BTreeSet::new();
        for engine in &self.engines {
            let name =
                engine.name.clone().unwrap_or_else(|| engine.capability.as_str().to_string());
            if !names.insert(name.clone()) {
                return invalid(format!(
                    "two engines are named {name:?}; give one of them a distinct `name`"
                ));
            }
            let Some(model) = catalog.get(&engine.model) else {
                return invalid(format!(
                    "engine {}: model {:?} is not in the catalog",
                    engine.engine, engine.model
                ));
            };
            if !crate::engines::serves(&engine.engine, &model.engine) {
                return invalid(format!(
                    "model {:?} is served by engine {:?}, not {:?}",
                    engine.model, model.engine, engine.engine
                ));
            }
            if !model.capabilities.contains(&engine.capability) {
                return invalid(format!(
                    "model {:?} does not provide capability {:?}",
                    engine.model,
                    engine.capability.as_str()
                ));
            }
            if !engine.extra_models.is_empty() && engine.engine != "speaches" {
                return invalid(format!(
                    "engine {name}: `extra-models` is for engines that load a model per request (speaches), not {:?}",
                    engine.engine
                ));
            }
            for extra in &engine.extra_models {
                let Some(m) = catalog.get(extra) else {
                    return invalid(format!(
                        "engine {name}: extra model {extra:?} is not in the catalog"
                    ));
                };
                if !crate::engines::serves(&engine.engine, &m.engine) || extra == &engine.model {
                    return invalid(format!(
                        "engine {name}: extra model {extra:?} must be another {:?} model",
                        engine.engine
                    ));
                }
            }
            crate::engines::validate(engine).map_err(|e| ConfigError::Invalid(e.to_string()))?;
            if crate::front::needs_front(self, engine) {
                let Some(internal) = crate::front::internal_port(engine) else {
                    return invalid(format!(
                        "engine {}: port {} is too high for a fronted engine's internal port (+{})",
                        engine.engine,
                        engine.port,
                        crate::front::INTERNAL_PORT_OFFSET
                    ));
                };
                if let Some(other) = ports.insert(
                    internal,
                    format!("engine {}'s internal port", engine.engine),
                ) {
                    return invalid(format!(
                        "port {internal} is used by both {other} and engine {}'s internal port",
                        engine.engine
                    ));
                }
            }
            if let Some(other) = ports.insert(
                engine.port,
                format!("engine {} ({})", engine.engine, engine.model),
            ) {
                return invalid(format!(
                    "port {} is used by both {other} and engine {}",
                    engine.port, engine.engine
                ));
            }
            if !(1..=10000).contains(&engine.cpu_weight) {
                return invalid(format!(
                    "engine {}: cpu-weight must be 1..=10000",
                    engine.engine
                ));
            }
            if !(-20..=19).contains(&engine.nice) {
                return invalid(format!("engine {}: nice must be -20..=19", engine.engine));
            }
            if engine.gpus.is_empty() && engine.gpu_memory_budget_mib.is_some() {
                return invalid(format!(
                    "engine {}: gpu-memory-budget-mib is set but the engine has no gpus",
                    engine.engine
                ));
            }
        }
        Ok(())
    }

    /// The ids of the models the configured engines use.
    pub fn enabled_models(&self) -> std::collections::BTreeSet<String> {
        self.engines.iter().map(|e| e.model.clone()).collect()
    }

    /// Evaluates the fail-closed commercial license gate for `entry` at time
    /// `now` (Inference-Node.md IN-AREQ13).
    pub fn evaluate_license_gate(
        &self,
        entry: &ModelEntry,
        now: DateTime<Utc>,
    ) -> LicenseGateVerdict {
        if !entry.public_hosting_requires_license {
            return LicenseGateVerdict::Allowed;
        }
        let matching: Vec<&CommercialLicenseRecord> =
            self.commercial_licenses.iter().filter(|rec| rec.model_id == entry.id).collect();
        let mut failures = Vec::new();
        for rec in &matching {
            match verify_commercial_record(rec, now) {
                Ok(()) => return LicenseGateVerdict::Allowed,
                Err(reason) => failures.push(reason),
            }
        }
        let detail = if matching.is_empty() {
            format!(
                "model {:?} ({}) requires an active commercial license for public hosting (IN-AREQ13); none configured",
                entry.id, entry.license
            )
        } else {
            format!(
                "model {:?} ({}) commercial license check failed (IN-AREQ13): {}",
                entry.id,
                entry.license,
                failures.join("; ")
            )
        };
        match self.exposure {
            ExposureMode::Internal => LicenseGateVerdict::InternalOnly { reason: detail },
            ExposureMode::Public => LicenseGateVerdict::Blocked { reason: detail },
        }
    }

    /// Strict license validation: fails if any configured engine (or extra
    /// model) is blocked by the commercial license gate at time `now`
    /// (Inference-Node.md IN-AREQ13).
    pub fn validate_strict_licenses(
        &self,
        catalog: &Catalog,
        now: DateTime<Utc>,
    ) -> Result<(), ConfigError> {
        for engine in &self.engines {
            for model_id in std::iter::once(&engine.model).chain(&engine.extra_models) {
                let Some(entry) = catalog.get(model_id) else {
                    continue;
                };
                if let LicenseGateVerdict::Blocked { reason } =
                    self.evaluate_license_gate(entry, now)
                {
                    return Err(ConfigError::Invalid(reason));
                }
            }
        }
        Ok(())
    }
}

fn verify_commercial_record(
    rec: &CommercialLicenseRecord,
    now: DateTime<Utc>,
) -> Result<(), String> {
    if rec.agreement_ref.trim().is_empty() {
        return Err("agreement_ref is empty".into());
    }
    if rec.licensee.trim().is_empty() {
        return Err("licensee is empty".into());
    }
    let expires = parse_expires_at(&rec.expires_at)?;
    if expires <= now {
        return Err(format!(
            "agreement {:?} expired at {}",
            rec.agreement_ref, rec.expires_at
        ));
    }
    let meta = std::fs::metadata(&rec.license_file).map_err(|e| {
        format!(
            "license_file {} is not readable: {e}",
            rec.license_file.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "license_file {} is not a regular file",
            rec.license_file.display()
        ));
    }
    let bytes = std::fs::read(&rec.license_file).map_err(|e| {
        format!(
            "license_file {} could not be read: {e}",
            rec.license_file.display()
        )
    })?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(format!(
            "license_file {} is empty",
            rec.license_file.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<(), ConfigError> {
        let file: ConfigFile = toml::from_str(text)?;
        file.node.validate(&Catalog::builtin()?)
    }

    /// IN-AREQ9: on a node reachable from the network every engine is
    /// fronted, including those that check a key themselves, because their
    /// own checks leave endpoints open (llama-server's /health and
    /// /v1/models). A loopback node, or one with no key, fronts nothing.
    #[test]
    fn a_networked_keyed_node_fronts_every_engine_and_a_loopback_one_none() {
        let engines = [
            ("llm", "llama-cpp", "qwen3guard-gen-0.6b-q8", 8774),
            ("stt", "speaches", "faster-whisper-large-v3", 8771),
        ];
        let mut body = String::new();
        for (cap, engine, model, port) in engines {
            body.push_str(&format!(
                "[[inference-node.engine]]\ncapability = \"{cap}\"\nengine = \"{engine}\"\nmodel = \"{model}\"\nport = {port}\n"
            ));
        }
        let networked: ConfigFile = toml::from_str(&format!(
            "[inference-node]\nlisten = \"0.0.0.0\"\napi-key-file = \"/run/key\"\n{body}"
        ))
        .unwrap();
        networked.node.validate(&Catalog::builtin().unwrap()).unwrap();
        for e in &networked.node.engines {
            assert!(
                crate::front::needs_front(&networked.node, e),
                "{} is not fronted",
                e.engine
            );
            let (inner, listen) = crate::front::effective(&networked.node, e);
            assert_eq!(listen, "127.0.0.1", "{} binds beyond loopback", e.engine);
            assert_eq!(inner.port, e.port + crate::front::INTERNAL_PORT_OFFSET);
        }
        let loopback: ConfigFile = toml::from_str(&format!(
            "[inference-node]\nlisten = \"127.0.0.1\"\napi-key-file = \"/run/key\"\n{body}"
        ))
        .unwrap();
        for e in &loopback.node.engines {
            assert!(
                !crate::front::needs_front(&loopback.node, e),
                "{} is fronted on loopback",
                e.engine
            );
        }
    }

    #[test]
    fn a_loopback_node_needs_no_key() {
        parse("[inference-node]\nlisten = \"127.0.0.1\"\n").unwrap();
    }

    #[test]
    fn a_networked_node_without_a_key_is_refused() {
        let err = parse("[inference-node]\nlisten = \"0.0.0.0\"\n").unwrap_err().to_string();
        assert!(err.contains("api-key-file is required"), "{err}");
    }

    #[test]
    fn an_engine_must_match_its_models_engine_and_capability() {
        let base = "[inference-node]\n[[inference-node.engine]]\nport = 8080\n";
        parse(&format!(
            "{base}capability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\n"
        ))
        .unwrap();
        let wrong_engine = parse(&format!(
            "{base}capability = \"llm\"\nengine = \"speaches\"\nmodel = \"smollm2-135m-q8\"\n"
        ));
        assert!(wrong_engine.unwrap_err().to_string().contains("served by engine"));
        let wrong_cap = parse(&format!(
            "{base}capability = \"tts\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\n"
        ));
        assert!(wrong_cap.unwrap_err().to_string().contains("does not provide capability"));
    }

    #[test]
    fn extra_models_are_for_speaches_and_must_be_other_speaches_models() {
        let base = "[inference-node]\n[[inference-node.engine]]\nport = 8771\ncapability = \"stt\"\nengine = \"speaches\"\nmodel = \"faster-whisper-large-v3-turbo\"\n";
        parse(&format!(
            "{base}extra-models = [\"faster-whisper-large-v3\"]\n"
        ))
        .unwrap();
        let unknown = parse(&format!("{base}extra-models = [\"no-such-model\"]\n"));
        assert!(unknown.unwrap_err().to_string().contains("not in the catalog"));
        let foreign = parse(&format!("{base}extra-models = [\"smollm2-135m-q8\"]\n"));
        assert!(foreign.unwrap_err().to_string().contains("must be another"));
        let itself = parse(&format!(
            "{base}extra-models = [\"faster-whisper-large-v3-turbo\"]\n"
        ));
        assert!(itself.unwrap_err().to_string().contains("must be another"));
        let llm = parse(
            "[inference-node]\n[[inference-node.engine]]\nport = 8080\ncapability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\nextra-models = [\"qwen3.6-35b-a3b-q4\"]\n",
        );
        assert!(llm.unwrap_err().to_string().contains("load a model per request"));
    }

    #[test]
    fn two_listeners_on_one_port_are_refused() {
        let text = "[inference-node]\nport = 8080\n[[inference-node.engine]]\ncapability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\nport = 8080\n";
        assert!(parse(text).unwrap_err().to_string().contains("port 8080 is used by both"));
    }

    #[test]
    fn unknown_keys_are_refused() {
        assert!(parse("[inference-node]\nlisten-adress = \"127.0.0.1\"\n").is_err());
    }

    #[test]
    fn public_exposure_blocks_drama3_without_a_valid_commercial_license() {
        let catalog = Catalog::builtin().unwrap();
        let drama = catalog.get("drama-3-int4").unwrap();
        let qwen_tts = catalog.get("qwen3-tts-1.7b-customvoice").unwrap();
        let kokoro = catalog.get("kokoro-82m-v1.0").unwrap();
        let now = parse_expires_at("2026-12-02T12:00:00Z").unwrap();

        let file: ConfigFile = toml::from_str(
            r#"[inference-node]
exposure = "public"
[[inference-node.engine]]
capability = "tts"
engine = "sglang-omni"
model = "drama-3-int4"
port = 8774
"#,
        )
        .unwrap();
        file.node.validate(&catalog).unwrap();

        let verdict = file.node.evaluate_license_gate(drama, now);
        assert!(
            matches!(verdict, LicenseGateVerdict::Blocked { .. }),
            "{verdict:?}"
        );
        assert!(!verdict.public_hosting_allowed());
        assert!(!verdict.may_start());
        let strict_err = file.node.validate_strict_licenses(&catalog, now).unwrap_err();
        assert!(
            strict_err.to_string().contains("drama-3-int4"),
            "{strict_err}"
        );

        // Permissive Apache-2.0 models are allowed in public exposure mode.
        assert_eq!(
            file.node.evaluate_license_gate(qwen_tts, now),
            LicenseGateVerdict::Allowed
        );
        assert_eq!(
            file.node.evaluate_license_gate(kokoro, now),
            LicenseGateVerdict::Allowed
        );
    }

    #[test]
    fn public_exposure_blocks_expired_or_missing_or_empty_license_files() {
        let catalog = Catalog::builtin().unwrap();
        let drama = catalog.get("drama-3-int4").unwrap();
        let now = parse_expires_at("2026-12-02T12:00:00Z").unwrap();
        let dir = tempfile::tempdir().unwrap();

        let valid_file = dir.path().join("fish-license.json");
        std::fs::write(&valid_file, r#"{"agreement":"FISH-2026-001"}"#).unwrap();

        let empty_file = dir.path().join("empty.json");
        std::fs::write(&empty_file, "   \n").unwrap();

        let missing_file = dir.path().join("does-not-exist.json");

        // Expired license
        let expired: ConfigFile = toml::from_str(&format!(
            r#"[inference-node]
exposure = "public"
[[inference-node.commercial_licenses]]
model_id = "drama-3-int4"
agreement_ref = "FISH-2025-OLD"
licensee = "Example Corp"
expires_at = "2026-12-01T23:59:59Z"
license_file = "{}"
"#,
            valid_file.display()
        ))
        .unwrap();
        expired.node.validate(&catalog).unwrap();
        let v = expired.node.evaluate_license_gate(drama, now);
        assert!(
            matches!(&v, LicenseGateVerdict::Blocked { reason } if reason.contains("expired")),
            "{v:?}"
        );

        // Missing license_file
        let missing: ConfigFile = toml::from_str(&format!(
            r#"[inference-node]
exposure = "public"
[[inference-node.commercial_licenses]]
model_id = "drama-3-int4"
agreement_ref = "FISH-2026-001"
licensee = "Example Corp"
expires_at = "2027-12-31"
license_file = "{}"
"#,
            missing_file.display()
        ))
        .unwrap();
        let v = missing.node.evaluate_license_gate(drama, now);
        assert!(
            matches!(&v, LicenseGateVerdict::Blocked { reason } if reason.contains("not readable")),
            "{v:?}"
        );

        // Empty license_file
        let empty: ConfigFile = toml::from_str(&format!(
            r#"[inference-node]
exposure = "public"
[[inference-node.commercial_licenses]]
model_id = "drama-3-int4"
agreement_ref = "FISH-2026-001"
licensee = "Example Corp"
expires_at = "2027-12-31"
license_file = "{}"
"#,
            empty_file.display()
        ))
        .unwrap();
        let v = empty.node.evaluate_license_gate(drama, now);
        assert!(
            matches!(&v, LicenseGateVerdict::Blocked { reason } if reason.contains("empty")),
            "{v:?}"
        );

        // Valid, non-expired license with readable non-empty license_file -> Allowed!
        let valid: ConfigFile = toml::from_str(&format!(
            r#"[inference-node]
exposure = "public"
[[inference-node.commercial_licenses]]
model_id = "drama-3-int4"
agreement_ref = "FISH-2026-001"
licensee = "Example Corp"
expires_at = "2027-12-31T23:59:59Z"
license_file = "{}"
[[inference-node.engine]]
capability = "tts"
engine = "sglang-omni"
model = "drama-3-int4"
port = 8774
"#,
            valid_file.display()
        ))
        .unwrap();
        valid.node.validate(&catalog).unwrap();
        assert_eq!(
            valid.node.evaluate_license_gate(drama, now),
            LicenseGateVerdict::Allowed
        );
        valid.node.validate_strict_licenses(&catalog, now).unwrap();
    }

    #[test]
    fn internal_exposure_allows_drama3_locally_with_public_hosting_disallowed() {
        let catalog = Catalog::builtin().unwrap();
        let drama = catalog.get("drama-3-int4").unwrap();
        let qwen_tts = catalog.get("qwen3-tts-1.7b-customvoice").unwrap();
        let kokoro = catalog.get("kokoro-82m-v1.0").unwrap();
        let now = parse_expires_at("2026-12-02T12:00:00Z").unwrap();

        let file: ConfigFile = toml::from_str(
            r#"[inference-node]
[[inference-node.engine]]
capability = "tts"
engine = "sglang-omni"
model = "drama-3-int4"
port = 8774
"#,
        )
        .unwrap();
        assert_eq!(file.node.exposure, ExposureMode::Internal);
        let verdict = file.node.evaluate_license_gate(drama, now);
        assert!(
            matches!(verdict, LicenseGateVerdict::InternalOnly { .. }),
            "{verdict:?}"
        );
        assert!(verdict.may_start());
        assert!(!verdict.public_hosting_allowed());
        file.node.validate_strict_licenses(&catalog, now).unwrap();

        // Permissive models remain public_hosting_allowed == true even in internal mode.
        assert!(file.node.evaluate_license_gate(qwen_tts, now).public_hosting_allowed());
        assert!(file.node.evaluate_license_gate(kokoro, now).public_hosting_allowed());
    }
}
