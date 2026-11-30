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

use serde::{Deserialize, Serialize};
use url::Url;

use crate::catalog::{Capability, Catalog, CatalogError};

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
    /// The program each engine kind runs (`llama-cpp`, `voice-talker`),
    /// when it is not the default found on `PATH`.
    #[serde(default)]
    pub programs: BTreeMap<String, PathBuf>,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<(), ConfigError> {
        let file: ConfigFile = toml::from_str(text)?;
        file.node.validate(&Catalog::builtin()?)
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
}
