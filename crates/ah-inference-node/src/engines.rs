// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How each engine is started (Inference-Node.md IN-AREQ1, § Components).
//!
//! An engine's launch is a pure function of its configuration, its model's
//! catalog entry and the model's directory, so it is tested without starting
//! anything, and the NixOS module and the supervisor start exactly the same
//! command (`ah-inference-node engine-command <name>` prints it).
//!
//! - `llama-cpp` runs `llama-server` with the flags the fleet's
//!   `mcl.llm-serve` used on gpu-server-001 (metacraft-labs/infra
//!   `scripts/llm-serve.sh` at `live` 6e60537c0, lines 400-416), so the
//!   IN7 cut-over changes the serving process, not its behaviour
//!   (<https://github.com/ggml-org/llama.cpp/tree/master/tools/server>).
//! - `voice-talker` runs Agent Harbor's talker server with the MiniCPM-o
//!   backend on the model's local directory (`server.py --backend minicpm
//!   --model <dir>`), which skips its Hugging Face download; the talker still
//!   checks the model's source digest itself.
//! - `speaches` (faster-whisper) finds models only through a Hugging Face
//!   cache tree (`models--<org>--<name>/{refs/main,snapshots/<rev>/…}`; its
//!   `hf_utils.py` at v0.9.0-rc.3), so the launch plan links such a tree,
//!   inside the model's directory, to the verified files, and runs it with
//!   `HF_HUB_OFFLINE=1`. A model is loaded by `POST /api/ps/<repo>` once the
//!   server answers, the warm-up step
//!   (<https://github.com/speaches-ai/speaches/tree/v0.9.0-rc.3>).
//! - `kokoro` runs Kokoro-FastAPI's app with uvicorn directly (skipping its
//!   image's download script), with `MODEL_DIR` holding a `v1_0` link to the
//!   model's directory and `VOICES_DIR` its `voices/`
//!   (<https://github.com/remsky/Kokoro-FastAPI/tree/v0.9.0>,
//!   `api/src/core/config.py`).
//!
//! Every engine's plan is pure: the links it needs and its warm-up request
//! are data, and the supervisor carries them out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::catalog::{Capability, ModelEntry};
use crate::config::EngineConfig;

/// The command that starts one engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The engine's own health endpoint, polled by the node.
    pub health_path: String,
    /// Symlinks to create before the start: (link, target).
    pub links: Vec<(PathBuf, PathBuf)>,
    /// Small files to write before the start: (path, contents).
    pub writes: Vec<(PathBuf, String)>,
    /// A `POST` path the node calls once, after the engine first answers its
    /// health endpoint (loads the model ahead of the first request).
    pub warmup_post: Option<String>,
    /// Whether the engine's own port checks the node's key (IN-AREQ9); set by
    /// [`apply_key`]. An engine without native key support stays open on its
    /// port, and the node says so.
    #[serde(default)]
    pub key_enforced: bool,
}

/// Why an engine cannot be launched as configured.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    #[error(
        "engine {0:?} is not one this node can start (known: llama-cpp, voice-talker, speaches, kokoro, vllm, sglang, vllm-omni, sglang-omni)"
    )]
    UnknownEngine(String),
    #[error("engine {engine}: argument {key:?} is not known (known: {known})")]
    UnknownArg {
        engine: String,
        key: String,
        known: String,
    },
    #[error("engine {engine}: argument {key:?} must be {expected}")]
    BadArg {
        engine: String,
        key: String,
        expected: &'static str,
    },
    #[error("model {0:?} has no .gguf file for llama.cpp")]
    NoGguf(String),
    #[error(
        "model {0:?} is not a Hugging Face repository file set; speaches needs its repository id"
    )]
    NotHuggingFace(String),
}

const LLAMA_ARGS: &[&str] = &[
    "context-per-slot",
    "slots",
    "ubatch",
    "batch",
    "kv-type",
    "threads",
    "threads-batch",
    "gpu-layers",
];
const TALKER_ARGS: &[&str] = &["prefill", "keep-warm", "voice-ref"];
const SPEACHES_ARGS: &[&str] = &["compute-type"];
const KOKORO_ARGS: &[&str] = &["voice"];
const VLLM_ARGS: &[&str] = &[
    "context",
    "slots",
    "gpu-memory-utilization",
    "kv-type",
    "load-strategy",
];
const SGLANG_ARGS: &[&str] = &[
    "context",
    "slots",
    "mem-fraction",
    "kv-type",
    "host-cache-ratio",
];
const VLLM_OMNI_ARGS: &[&str] = &[
    "gpu-memory-utilization",
    "context",
    "slots",
    "load-strategy",
    "stage-configs-path",
    "voice",
];
const SGLANG_OMNI_ARGS: &[&str] = &["tp-size", "mem-fraction", "context", "slots", "voice"];

/// Whether engine `engine` can serve a model the catalog lists for
/// `model_engine`. vLLM and SGLang both load a Hugging Face safetensors
/// directory, so a model listed for one is served by the other too (one
/// download for both); every other engine serves only its own models.
pub fn serves(engine: &str, model_engine: &str) -> bool {
    engine == model_engine
        || matches!(
            (engine, model_engine),
            ("sglang", "vllm") | ("vllm", "sglang")
        )
}

/// The program each engine kind runs when the configuration does not name
/// one: found on `PATH` (the NixOS module and the image put them there).
pub fn default_program(engine: &str) -> Option<&'static str> {
    match engine {
        "llama-cpp" => Some("llama-server"),
        "voice-talker" => Some("ah-voice-talker"),
        "speaches" => Some("ah-speaches"),
        "kokoro" => Some("ah-kokoro-fastapi"),
        "vllm" => Some("ah-vllm"),
        "sglang" => Some("ah-sglang"),
        "vllm-omni" => Some("ah-vllm-omni"),
        "sglang-omni" => Some("ah-sglang-omni"),
        _ => None,
    }
}

fn check_args(cfg: &EngineConfig, known: &[&str]) -> Result<(), LaunchError> {
    for key in cfg.args.keys() {
        if !known.contains(&key.as_str()) {
            return Err(LaunchError::UnknownArg {
                engine: cfg.engine.clone(),
                key: key.clone(),
                known: known.join(", "),
            });
        }
    }
    Ok(())
}

fn int_arg(cfg: &EngineConfig, key: &str, default: i64) -> Result<i64, LaunchError> {
    match cfg.args.get(key) {
        None => Ok(default),
        Some(toml::Value::Integer(v)) if *v > 0 => Ok(*v),
        Some(_) => Err(LaunchError::BadArg {
            engine: cfg.engine.clone(),
            key: key.into(),
            expected: "a positive integer",
        }),
    }
}

fn str_arg(cfg: &EngineConfig, key: &str, default: &str) -> Result<String, LaunchError> {
    match cfg.args.get(key) {
        None => Ok(default.into()),
        Some(toml::Value::String(v)) if !v.is_empty() => Ok(v.clone()),
        Some(_) => Err(LaunchError::BadArg {
            engine: cfg.engine.clone(),
            key: key.into(),
            expected: "a non-empty string",
        }),
    }
}

/// Validates an engine's arguments without building its command.
pub fn validate(cfg: &EngineConfig) -> Result<(), LaunchError> {
    match cfg.engine.as_str() {
        "llama-cpp" => {
            check_args(cfg, LLAMA_ARGS)?;
            for k in [
                "context-per-slot",
                "slots",
                "ubatch",
                "batch",
                "threads",
                "threads-batch",
                "gpu-layers",
            ] {
                int_arg(cfg, k, 1)?;
            }
            str_arg(cfg, "kv-type", "q8_0")?;
            Ok(())
        }
        "voice-talker" => {
            check_args(cfg, TALKER_ARGS)?;
            str_arg(cfg, "prefill", "incremental")?;
            str_arg(cfg, "voice-ref", "x")?;
            Ok(())
        }
        "speaches" => {
            check_args(cfg, SPEACHES_ARGS)?;
            str_arg(cfg, "compute-type", "float16")?;
            Ok(())
        }
        "kokoro" => {
            check_args(cfg, KOKORO_ARGS)?;
            str_arg(cfg, "voice", "af_heart")?;
            Ok(())
        }
        "vllm" => {
            check_args(cfg, VLLM_ARGS)?;
            int_arg(cfg, "context", 1)?;
            int_arg(cfg, "slots", 1)?;
            str_arg(cfg, "kv-type", "auto")?;
            gpu_memory_fraction(cfg)?;
            vllm_load_strategy(cfg)?;
            Ok(())
        }
        "sglang" => {
            check_args(cfg, SGLANG_ARGS)?;
            int_arg(cfg, "context", 1)?;
            int_arg(cfg, "slots", 1)?;
            str_arg(cfg, "kv-type", "auto")?;
            fraction_arg(cfg, "mem-fraction", "0.88")?;
            if cfg.args.contains_key("host-cache-ratio") {
                positive_number_arg(cfg, "host-cache-ratio")?;
            }
            Ok(())
        }
        "vllm-omni" => {
            check_args(cfg, VLLM_OMNI_ARGS)?;
            gpu_memory_fraction(cfg)?;
            int_arg(cfg, "context", 1)?;
            int_arg(cfg, "slots", 1)?;
            vllm_load_strategy(cfg)?;
            str_arg(cfg, "stage-configs-path", "x")?;
            str_arg(cfg, "voice", "Ryan")?;
            Ok(())
        }
        "sglang-omni" => {
            check_args(cfg, SGLANG_OMNI_ARGS)?;
            int_arg(cfg, "tp-size", 1)?;
            fraction_arg(cfg, "mem-fraction", "0.88")?;
            int_arg(cfg, "context", 1)?;
            int_arg(cfg, "slots", 1)?;
            str_arg(cfg, "voice", "default")?;
            Ok(())
        }
        other => Err(LaunchError::UnknownEngine(other.into())),
    }
}

/// vLLM's `--safetensors-load-strategy`, when configured: how it reads the
/// checkpoint. vLLM's default memory-maps the files and prefetches them
/// only on NFS or Lustre; on another filesystem, ZFS included, the workers
/// then read them in small random pieces, which took 1,203 s for the
/// catalog's 23 GB AWQ checkpoint in IN11's window of 2026-11-30.
/// `prefetch` reads the files into the page cache first; `eager` reads
/// them into memory; `lazy` is plain memory-mapping. Unset keeps vLLM's
/// default. Values from vLLM 0.34's `LoadConfig.safetensors_load_strategy`
/// (vllm/config/load.py); its `torchao` value is for torchao checkpoints,
/// which the catalog has none of, so the node refuses it.
fn vllm_load_strategy(cfg: &EngineConfig) -> Result<Option<String>, LaunchError> {
    if !cfg.args.contains_key("load-strategy") {
        return Ok(None);
    }
    let v = str_arg(cfg, "load-strategy", "")?;
    if matches!(v.as_str(), "lazy" | "eager" | "prefetch") {
        Ok(Some(v))
    } else {
        Err(LaunchError::BadArg {
            engine: cfg.engine.clone(),
            key: "load-strategy".into(),
            expected: "one of \"lazy\", \"eager\" or \"prefetch\"",
        })
    }
}

/// vLLM's `--gpu-memory-utilization`: a fraction in (0, 1], given as a
/// string ("0.92") so the TOML stays exact. Defaults to vLLM's own 0.90.
fn gpu_memory_fraction(cfg: &EngineConfig) -> Result<String, LaunchError> {
    fraction_arg(cfg, "gpu-memory-utilization", "0.90")
}

/// A fraction in (0, 1], given as a string so the TOML stays exact.
fn fraction_arg(cfg: &EngineConfig, key: &str, default: &str) -> Result<String, LaunchError> {
    let v = str_arg(cfg, key, default)?;
    match v.parse::<f64>() {
        Ok(f) if f > 0.0 && f <= 1.0 => Ok(v),
        _ => Err(LaunchError::BadArg {
            engine: cfg.engine.clone(),
            key: key.into(),
            expected: "a fraction in (0, 1], as a string such as \"0.90\"",
        }),
    }
}

/// A positive number, given as a string ("2.0").
fn positive_number_arg(cfg: &EngineConfig, key: &str) -> Result<String, LaunchError> {
    let v = str_arg(cfg, key, "1")?;
    match v.parse::<f64>() {
        Ok(f) if f > 0.0 => Ok(v),
        _ => Err(LaunchError::BadArg {
            engine: cfg.engine.clone(),
            key: key.into(),
            expected: "a positive number, as a string such as \"2.0\"",
        }),
    }
}

/// The Hugging Face repository (`org/name`) a model's files come from, read
/// from its first file's `…/<org>/<name>/resolve/<rev>/…` URL.
fn hf_repo(model: &ModelEntry) -> Option<String> {
    let url = &model.files.first()?.url;
    if url.host_str() != Some("huggingface.co") {
        return None;
    }
    let seg: Vec<&str> = url.path_segments()?.collect();
    let at = seg.iter().position(|s| *s == "resolve")?;
    (at == 2).then(|| format!("{}/{}", seg[0], seg[1]))
}

/// The command that starts `cfg`'s engine on `model`, whose files are in
/// `model_dir`, listening on `listen`.
pub fn launch(
    cfg: &EngineConfig,
    model: &ModelEntry,
    model_dir: &Path,
    listen: &str,
    program: Option<&Path>,
) -> Result<Launch, LaunchError> {
    launch_with_extras(cfg, model, model_dir, &[], listen, program)
}

/// [`launch`], with the engine's `extra-models` (each with the directory
/// that holds its verified files) served beside `model`.
pub fn launch_with_extras(
    cfg: &EngineConfig,
    model: &ModelEntry,
    model_dir: &Path,
    extras: &[(&ModelEntry, &Path)],
    listen: &str,
    program: Option<&Path>,
) -> Result<Launch, LaunchError> {
    validate(cfg)?;
    let program = program
        .map(Path::to_path_buf)
        .or_else(|| default_program(&cfg.engine).map(PathBuf::from))
        .ok_or_else(|| LaunchError::UnknownEngine(cfg.engine.clone()))?;
    let mut env = BTreeMap::new();
    // Each engine sees only its own GPUs (IN-AREQ7); a CPU engine sees none.
    let visible: Vec<String> = cfg.gpus.iter().map(u32::to_string).collect();
    env.insert("CUDA_VISIBLE_DEVICES".to_string(), visible.join(","));
    match cfg.engine.as_str() {
        "llama-cpp" => {
            let gguf = model
                .files
                .iter()
                .find(|f| f.path.ends_with(".gguf"))
                .ok_or_else(|| LaunchError::NoGguf(model.id.clone()))?;
            let slots = int_arg(cfg, "slots", 4)?;
            let per_slot = int_arg(cfg, "context-per-slot", 8192)?;
            let kv = str_arg(cfg, "kv-type", "q8_0")?;
            let default_layers = if cfg.gpus.is_empty() { 0 } else { 99 };
            let mut args = vec![
                "--model".into(),
                model_dir.join(&gguf.path).display().to_string(),
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                // llama-server's -c is the total context, shared by the slots.
                "--ctx-size".into(),
                (per_slot * slots).to_string(),
                "--parallel".into(),
                slots.to_string(),
                "--jinja".into(),
                "--flash-attn".into(),
                "on".into(),
                "--n-gpu-layers".into(),
                int_arg(cfg, "gpu-layers", default_layers)?.to_string(),
                "--threads".into(),
                int_arg(cfg, "threads", 8)?.to_string(),
                "--threads-batch".into(),
                int_arg(cfg, "threads-batch", 16)?.to_string(),
                "--cache-type-k".into(),
                kv.clone(),
                "--cache-type-v".into(),
                kv,
                "--ubatch-size".into(),
                int_arg(cfg, "ubatch", 512)?.to_string(),
                "--batch-size".into(),
                int_arg(cfg, "batch", 512)?.to_string(),
            ];
            if cfg.gpus.len() > 1 {
                args.extend([
                    "--split-mode".into(),
                    "layer".into(),
                    "--tensor-split".into(),
                    vec!["1"; cfg.gpus.len()].join(","),
                ]);
            }
            if let Some(alias) = &cfg.alias {
                args.extend(["--alias".into(), alias.clone()]);
            }
            if cfg.capability == Capability::Embeddings {
                args.push("--embeddings".into());
            }
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "voice-talker" => {
            let mut args = vec![
                "--backend".into(),
                "minicpm".into(),
                "--model".into(),
                model_dir.display().to_string(),
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                "--prefill".into(),
                str_arg(cfg, "prefill", "incremental")?,
            ];
            if let Some(toml::Value::String(r)) = cfg.args.get("voice-ref") {
                args.extend(["--voice-ref".into(), r.clone()]);
            }
            // The model is local; the talker must never reach the Hub.
            env.insert("HF_HUB_OFFLINE".into(), "1".into());
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "speaches" => {
            let repo =
                hf_repo(model).ok_or_else(|| LaunchError::NotHuggingFace(model.id.clone()))?;
            // An HF cache tree inside the model's directory, linked to the
            // verified files: models--<org>--<name>/refs/main holds the
            // revision, and snapshots/<rev>/<file> links to the file.
            // The extra models (clients name them per request) get their own
            // repository trees in the same cache.
            let cache = model_dir.join(".hf-cache");
            let mut links = Vec::new();
            let mut writes = Vec::new();
            for (m, dir, repo) in std::iter::once((model, model_dir, repo.clone()))
                .chain(extras.iter().map(|(m, d)| (*m, *d, hf_repo(m).unwrap_or_default())))
            {
                if repo.is_empty() {
                    return Err(LaunchError::NotHuggingFace(m.id.clone()));
                }
                let repo_dir = cache.join(format!("models--{}", repo.replace('/', "--")));
                let snapshot = repo_dir.join("snapshots").join(&m.revision);
                links.extend(m.files.iter().map(|f| (snapshot.join(&f.path), dir.join(&f.path))));
                writes.push((repo_dir.join("refs/main"), m.revision.clone()));
            }
            env.insert("HF_HUB_CACHE".into(), cache.display().to_string());
            for (k, v) in [
                ("HF_HUB_OFFLINE", "1"),
                ("HF_HUB_ENABLE_HF_TRANSFER", "0"),
                ("HF_HUB_DISABLE_TELEMETRY", "1"),
                ("GRADIO_ANALYTICS_ENABLED", "False"),
                ("DO_NOT_TRACK", "1"),
                ("ENABLE_UI", "false"),
                ("STT_MODEL_TTL", "-1"),
            ] {
                env.insert(k.into(), v.into());
            }
            let gpu = !cfg.gpus.is_empty();
            env.insert(
                "WHISPER__INFERENCE_DEVICE".into(),
                if gpu { "cuda" } else { "cpu" }.into(),
            );
            env.insert(
                "WHISPER__COMPUTE_TYPE".into(),
                str_arg(cfg, "compute-type", if gpu { "float16" } else { "int8" })?,
            );
            if !gpu {
                // Speaches asks ONNX Runtime for its CUDA provider whenever
                // it is compiled in (its VAD); with no GPU and no driver that
                // crashes the process instead of falling back to the CPU, so
                // a CPU engine excludes it (Speaches' `OrtOptions`, nested
                // settings with `__`).
                env.insert(
                    "UNSTABLE_ORT_OPTS__EXCLUDE_PROVIDERS".into(),
                    r#"["TensorrtExecutionProvider","CUDAExecutionProvider"]"#.into(),
                );
            }
            env.insert("UVICORN_HOST".into(), listen.into());
            env.insert("UVICORN_PORT".into(), cfg.port.to_string());
            Ok(Launch {
                program,
                args: vec![
                    "--host".into(),
                    listen.into(),
                    "--port".into(),
                    cfg.port.to_string(),
                ],
                env,
                health_path: "/health".into(),
                links,
                writes,
                warmup_post: Some(format!("/api/ps/{repo}")),
                key_enforced: false,
            })
        }
        "vllm" => {
            // vLLM serves the model's directory of safetensors directly
            // (https://docs.vllm.ai/en/latest/serving/openai_compatible_server.html),
            // split tensor-parallel across the engine's GPUs, with automatic
            // prefix caching on (IN-AREQ12). The model's own tokenizer and
            // chat template are in its directory, so nothing reaches the Hub.
            for (k, v) in [
                ("HF_HUB_OFFLINE", "1"),
                ("TRANSFORMERS_OFFLINE", "1"),
                ("VLLM_NO_USAGE_STATS", "1"),
                ("DO_NOT_TRACK", "1"),
            ] {
                env.insert(k.into(), v.into());
            }
            let tp = cfg.gpus.len().max(1);
            let served = cfg.alias.clone().unwrap_or_else(|| model.id.clone());
            let mut args: Vec<String> = vec![
                "serve".into(),
                model_dir.display().to_string(),
                "--served-model-name".into(),
                served,
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                "--tensor-parallel-size".into(),
                tp.to_string(),
                "--max-model-len".into(),
                int_arg(cfg, "context", 32768)?.to_string(),
                "--max-num-seqs".into(),
                int_arg(cfg, "slots", 8)?.to_string(),
                "--gpu-memory-utilization".into(),
                gpu_memory_fraction(cfg)?,
                "--kv-cache-dtype".into(),
                str_arg(cfg, "kv-type", "auto")?,
                "--enable-prefix-caching".into(),
            ];
            if let Some(strategy) = vllm_load_strategy(cfg)? {
                args.extend(["--safetensors-load-strategy".into(), strategy]);
            }
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "sglang" => {
            // SGLang's server (https://docs.sglang.io/), on the model's
            // safetensors directory, split tensor-parallel across the
            // engine's GPUs. Its radix-tree prefix cache is on by default
            // (IN-AREQ12); `host-cache-ratio` turns on its hierarchical cache,
            // which keeps evicted prefixes in host RAM (HiCache), sized as
            // that multiple of the GPU cache. SGLang takes a key only on its
            // command line, where every local user could read it, so it gets
            // no key; the node's front checks it (front::needs_front).
            for (k, v) in [
                ("HF_HUB_OFFLINE", "1"),
                ("TRANSFORMERS_OFFLINE", "1"),
                ("SGLANG_DISABLE_USAGE_STATS", "1"),
                ("DO_NOT_TRACK", "1"),
            ] {
                env.insert(k.into(), v.into());
            }
            let tp = cfg.gpus.len().max(1);
            let served = cfg.alias.clone().unwrap_or_else(|| model.id.clone());
            let mut args = vec![
                "--model-path".into(),
                model_dir.display().to_string(),
                "--served-model-name".into(),
                served,
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                "--tp-size".into(),
                tp.to_string(),
                "--context-length".into(),
                int_arg(cfg, "context", 32768)?.to_string(),
                "--max-running-requests".into(),
                int_arg(cfg, "slots", 8)?.to_string(),
                "--mem-fraction-static".into(),
                fraction_arg(cfg, "mem-fraction", "0.88")?,
                "--kv-cache-dtype".into(),
                str_arg(cfg, "kv-type", "auto")?,
                // Cached prompt tokens in the OpenAI usage field
                // (usage.prompt_tokens_details.cached_tokens), which IN-AREQ12
                // reports to clients; SGLang leaves it out unless asked.
                "--enable-cache-report".into(),
            ];
            if cfg.args.contains_key("host-cache-ratio") {
                args.extend([
                    "--enable-hierarchical-cache".into(),
                    "--hicache-ratio".into(),
                    positive_number_arg(cfg, "host-cache-ratio")?,
                ]);
            }
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "vllm-omni" => {
            // vLLM-Omni serves multimodal / TTS safetensors checkpoints (such as
            // Qwen3-TTS 1.7B CustomVoice) behind OpenAI /v1/audio/speech, offline
            // from the verified model directory. Like vLLM, it enforces
            // VLLM_API_KEY natively from the environment.
            for (k, v) in [
                ("HF_HUB_OFFLINE", "1"),
                ("TRANSFORMERS_OFFLINE", "1"),
                ("VLLM_NO_USAGE_STATS", "1"),
                ("DO_NOT_TRACK", "1"),
            ] {
                env.insert(k.into(), v.into());
            }
            if let Some(toml::Value::String(voice)) = cfg.args.get("voice") {
                env.insert("DEFAULT_VOICE".into(), voice.clone());
            }
            let tp = cfg.gpus.len().max(1);
            let served = cfg.alias.clone().unwrap_or_else(|| model.id.clone());
            let mut args: Vec<String> = vec![
                "serve".into(),
                model_dir.display().to_string(),
                "--omni".into(),
                "--served-model-name".into(),
                served,
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                "--tensor-parallel-size".into(),
                tp.to_string(),
                "--gpu-memory-utilization".into(),
                gpu_memory_fraction(cfg)?,
            ];
            if cfg.args.contains_key("context") {
                args.extend([
                    "--max-model-len".into(),
                    int_arg(cfg, "context", 4096)?.to_string(),
                ]);
            }
            if cfg.args.contains_key("slots") {
                args.extend([
                    "--max-num-seqs".into(),
                    int_arg(cfg, "slots", 4)?.to_string(),
                ]);
            }
            if cfg.args.contains_key("stage-configs-path") {
                args.extend([
                    "--stage-configs-path".into(),
                    str_arg(cfg, "stage-configs-path", "")?,
                ]);
            }
            if let Some(strategy) = vllm_load_strategy(cfg)? {
                args.extend(["--safetensors-load-strategy".into(), strategy]);
            }
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "sglang-omni" => {
            // SGLang-Omni serves expressive TTS checkpoints (such as Fish Audio
            // Drama 3) behind OpenAI /v1/audio/speech, offline from the verified
            // model directory, defaulting to `tp-size = 1` (TP > 1 corrupts GPTQ
            // weights of Gated DeltaNet layers in sglang 0.5.23). Like SGLang,
            // it is fronted by the node's key-checking front so keys never
            // appear on the command line.
            for (k, v) in [
                ("HF_HUB_OFFLINE", "1"),
                ("TRANSFORMERS_OFFLINE", "1"),
                ("SGLANG_DISABLE_USAGE_STATS", "1"),
                ("DO_NOT_TRACK", "1"),
            ] {
                env.insert(k.into(), v.into());
            }
            if let Some(toml::Value::String(voice)) = cfg.args.get("voice") {
                env.insert("DEFAULT_VOICE".into(), voice.clone());
            }
            // Default tp_size to 1: TP > 1 corrupts GPTQ weights of Gated
            // DeltaNet layers in sglang 0.5.23 (e.g. Fish Audio Drama 3).
            // Operators may override explicitly with `tp-size` when safe.
            let tp = int_arg(cfg, "tp-size", 1)?;
            let served = cfg.alias.clone().unwrap_or_else(|| model.id.clone());
            let mut args = vec![
                "serve".into(),
                "--model-path".into(),
                model_dir.display().to_string(),
                "--served-model-name".into(),
                served,
                "--host".into(),
                listen.into(),
                "--port".into(),
                cfg.port.to_string(),
                "--tp-size".into(),
                tp.to_string(),
                "--mem-fraction-static".into(),
                fraction_arg(cfg, "mem-fraction", "0.88")?,
            ];
            if cfg.args.contains_key("context") {
                args.extend([
                    "--context-length".into(),
                    int_arg(cfg, "context", 8192)?.to_string(),
                ]);
            }
            if cfg.args.contains_key("slots") {
                args.extend([
                    "--max-running-requests".into(),
                    int_arg(cfg, "slots", 4)?.to_string(),
                ]);
            }
            Ok(Launch {
                program,
                args,
                env,
                health_path: "/health".into(),
                links: Vec::new(),
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        "kokoro" => {
            // MODEL_DIR/v1_0/kokoro-v1_0.pth, with config.json beside it.
            let wrap = model_dir.join(".kokoro");
            let links = vec![(wrap.join("v1_0"), model_dir.to_path_buf())];
            env.insert("MODEL_DIR".into(), wrap.display().to_string());
            env.insert(
                "VOICES_DIR".into(),
                model_dir.join("voices").display().to_string(),
            );
            env.insert("DEFAULT_VOICE".into(), str_arg(cfg, "voice", "af_heart")?);
            env.insert("USE_GPU".into(), (!cfg.gpus.is_empty()).to_string());
            env.insert("HF_HUB_OFFLINE".into(), "1".into());
            env.insert("TRANSFORMERS_OFFLINE".into(), "1".into());
            env.insert("HOST".into(), listen.into());
            env.insert("PORT".into(), cfg.port.to_string());
            Ok(Launch {
                program,
                args: vec![
                    "--host".into(),
                    listen.into(),
                    "--port".into(),
                    cfg.port.to_string(),
                ],
                env,
                health_path: "/health".into(),
                links,
                writes: Vec::new(),
                warmup_post: None,
                key_enforced: false,
            })
        }
        other => Err(LaunchError::UnknownEngine(other.into())),
    }
}

/// Makes the engine's own port require the node's bearer key (IN-AREQ9),
/// where the engine supports it:
///
/// - `llama-cpp`: `--api-key-file <file>` (llama-server checks
///   `Authorization: Bearer` on its API routes);
/// - `speaches`: `API_KEY=<key>` (its `config.py` setting of that name).
///
/// `voice-talker`, `kokoro`, `sglang` and `sglang-omni` get no key here
/// (`key_enforced` stays false). On a node reachable from the network every
/// engine, these included, sits behind the node's key-checking front
/// (front::needs_front), because no engine's own check covers every endpoint.
pub fn apply_key(launch: &mut Launch, engine: &str, key_file: &Path, key: &str) {
    match engine {
        "llama-cpp" => {
            launch.args.push("--api-key-file".into());
            launch.args.push(key_file.display().to_string());
            launch.key_enforced = true;
        }
        "speaches" => {
            launch.env.insert("API_KEY".into(), key.to_string());
            launch.key_enforced = true;
        }
        // vLLM and vLLM-Omni check `Authorization: Bearer` on their OpenAI routes
        // when VLLM_API_KEY is set; the environment keeps it off the command line.
        "vllm" | "vllm-omni" => {
            launch.env.insert("VLLM_API_KEY".into(), key.to_string());
            launch.key_enforced = true;
        }
        _ => {}
    }
}

/// Creates the plan's links and files, replacing stale ones. Idempotent: an
/// existing link to the same target is kept.
pub fn apply_plan(launch: &Launch) -> std::io::Result<()> {
    for (link, target) in &launch.links {
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::read_link(link) {
            Ok(existing) if existing == *target => continue,
            Ok(_) => std::fs::remove_file(link)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Something that is not a link is in the way: replace it.
            Err(_) => std::fs::remove_file(link)?,
        }
        std::os::unix::fs::symlink(target, link)?;
    }
    for (path, contents) in &launch.writes {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, contents)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;

    fn engine(text: &str) -> EngineConfig {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn llama_gets_the_fleet_flags_for_two_gpus() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("qwen3.6-35b-a3b-q4").unwrap();
        let cfg = engine(
            r#"capability = "llm"
engine = "llama-cpp"
model = "qwen3.6-35b-a3b-q4"
alias = "local-default"
port = 8080
gpus = [0, 1]
args = { context-per-slot = 262144, slots = 8 }"#,
        );
        let l = launch(
            &cfg,
            model,
            Path::new("/m/qwen3.6-35b-a3b-q4"),
            "0.0.0.0",
            None,
        )
        .unwrap();
        assert_eq!(l.program, PathBuf::from("llama-server"));
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "0,1");
        let a = l.args.join(" ");
        for want in [
            "--model /m/qwen3.6-35b-a3b-q4/Qwen3.6-35B-A3B-UD-Q4_K_M.gguf",
            "--ctx-size 2097152",
            "--parallel 8",
            "--n-gpu-layers 99",
            "--cache-type-k q8_0 --cache-type-v q8_0",
            "--ubatch-size 512 --batch-size 512",
            "--split-mode layer --tensor-split 1,1",
            "--alias local-default",
            "--host 0.0.0.0 --port 8080",
        ] {
            assert!(a.contains(want), "missing {want:?} in {a}");
        }
    }

    #[test]
    fn a_cpu_llama_offloads_nothing_and_sees_no_gpu() {
        let catalog = Catalog::builtin().unwrap();
        let cfg = engine(
            "capability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\nport = 18080\n",
        );
        let l = launch(
            &cfg,
            catalog.get("smollm2-135m-q8").unwrap(),
            Path::new("/m"),
            "127.0.0.1",
            None,
        )
        .unwrap();
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "");
        assert!(l.args.join(" ").contains("--n-gpu-layers 0"));
        assert!(!l.args.contains(&"--split-mode".to_string()));
    }

    #[test]
    fn the_talker_runs_offline_on_the_local_model() {
        let catalog = Catalog::builtin().unwrap();
        let cfg = engine(
            "capability = \"dialogue\"\nengine = \"voice-talker\"\nmodel = \"minicpm-o-4.5\"\nport = 8770\ngpus = [0]\n",
        );
        let l = launch(
            &cfg,
            catalog.get("minicpm-o-4.5").unwrap(),
            Path::new("/m/minicpm-o-4.5"),
            "0.0.0.0",
            None,
        )
        .unwrap();
        assert_eq!(
            l.args[..4],
            ["--backend", "minicpm", "--model", "/m/minicpm-o-4.5"].map(String::from)
        );
        assert_eq!(l.env["HF_HUB_OFFLINE"], "1");
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "0");
    }

    #[test]
    fn unknown_and_malformed_arguments_are_refused() {
        let bad = engine(
            "capability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"x\"\nport = 1\nargs = { contxt = 4 }\n",
        );
        assert!(matches!(
            validate(&bad),
            Err(LaunchError::UnknownArg { .. })
        ));
        let bad = engine(
            "capability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"x\"\nport = 1\nargs = { slots = \"8\" }\n",
        );
        assert!(matches!(validate(&bad), Err(LaunchError::BadArg { .. })));
    }

    #[test]
    fn speaches_gets_an_offline_hf_cache_tree_linked_to_the_verified_files() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("faster-whisper-large-v3").unwrap();
        let cfg = engine(
            "capability = \"stt\"\nengine = \"speaches\"\nmodel = \"faster-whisper-large-v3\"\nport = 8771\ngpus = [1]\n",
        );
        let dir = Path::new("/m/faster-whisper-large-v3");
        let l = launch(&cfg, model, dir, "0.0.0.0", None).unwrap();
        let snap = format!(
            "/m/faster-whisper-large-v3/.hf-cache/models--Systran--faster-whisper-large-v3/snapshots/{}",
            model.revision
        );
        assert!(l.links.contains(&(
            PathBuf::from(format!("{snap}/model.bin")),
            dir.join("model.bin")
        )));
        assert_eq!(l.links.len(), model.files.len());
        assert_eq!(
            l.writes,
            vec![(
                PathBuf::from(
                    "/m/faster-whisper-large-v3/.hf-cache/models--Systran--faster-whisper-large-v3/refs/main"
                ),
                model.revision.clone()
            )]
        );
        assert_eq!(l.env["HF_HUB_OFFLINE"], "1");
        assert_eq!(l.env["WHISPER__INFERENCE_DEVICE"], "cuda");
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "1");
        // A GPU engine keeps Speaches' own ONNX Runtime provider choice.
        assert!(!l.env.contains_key("UNSTABLE_ORT_OPTS__EXCLUDE_PROVIDERS"));
        assert_eq!(
            l.warmup_post.as_deref(),
            Some("/api/ps/Systran/faster-whisper-large-v3")
        );
    }

    /// vLLM serves the model's safetensors directory, tensor-parallel across
    /// the engine's GPUs, with prefix caching on (IN-AREQ12), and takes the
    /// node's key from the environment, never the command line.
    #[test]
    fn vllm_serves_the_directory_tensor_parallel_with_prefix_caching() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("qwen3.6-35b-a3b-awq4").unwrap();
        let cfg = engine(
            "capability = \"llm\"\nengine = \"vllm\"\nmodel = \"qwen3.6-35b-a3b-awq4\"\nalias = \"local-default\"\nport = 8080\ngpus = [0, 1]\nargs = { context = 65536, slots = 4, gpu-memory-utilization = \"0.92\", kv-type = \"fp8\" }\n",
        );
        let mut l = launch(&cfg, model, Path::new("/m/awq"), "0.0.0.0", None).unwrap();
        assert_eq!(l.program, PathBuf::from("ah-vllm"));
        let a = l.args.join(" ");
        for want in [
            "serve /m/awq",
            "--served-model-name local-default",
            "--tensor-parallel-size 2",
            "--max-model-len 65536",
            "--max-num-seqs 4",
            "--gpu-memory-utilization 0.92",
            "--kv-cache-dtype fp8",
            "--enable-prefix-caching",
            "--port 8080",
        ] {
            assert!(a.contains(want), "{want} missing from {a}");
        }
        assert_eq!(l.env["HF_HUB_OFFLINE"], "1");
        apply_key(&mut l, "vllm", Path::new("/run/secrets/k"), "s3cret");
        assert_eq!(l.env["VLLM_API_KEY"], "s3cret");
        assert!(l.key_enforced);
        assert!(
            !l.args.join(" ").contains("s3cret"),
            "the key is never an argument"
        );

        let bad = engine(
            "capability = \"llm\"\nengine = \"vllm\"\nmodel = \"qwen3.6-35b-a3b-awq4\"\nport = 8080\nargs = { gpu-memory-utilization = \"1.5\" }\n",
        );
        assert!(matches!(validate(&bad), Err(LaunchError::BadArg { .. })));
        // No load strategy unless one is configured: vLLM's own default.
        assert!(!a.contains("--safetensors-load-strategy"), "{a}");
    }

    /// A configured load strategy reaches vLLM; anything but lazy, eager or
    /// prefetch is refused before the engine starts.
    #[test]
    fn vllm_takes_a_configured_safetensors_load_strategy() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("qwen3.6-35b-a3b-awq4").unwrap();
        let cfg = engine(
            "capability = \"llm\"\nengine = \"vllm\"\nmodel = \"qwen3.6-35b-a3b-awq4\"\nport = 8080\ngpus = [0, 1]\nargs = { load-strategy = \"prefetch\" }\n",
        );
        validate(&cfg).unwrap();
        let l = launch(&cfg, model, Path::new("/m/awq"), "127.0.0.1", None).unwrap();
        assert!(
            l.args.join(" ").contains("--safetensors-load-strategy prefetch"),
            "{:?}",
            l.args
        );
        for bad in ["torchao", "fast", ""] {
            let cfg = engine(&format!(
                "capability = \"llm\"\nengine = \"vllm\"\nmodel = \"qwen3.6-35b-a3b-awq4\"\nport = 8080\nargs = {{ load-strategy = \"{bad}\" }}\n"
            ));
            assert!(
                matches!(validate(&cfg), Err(LaunchError::BadArg { .. })),
                "{bad} was accepted"
            );
        }
    }

    /// SGLang serves the vLLM-listed safetensors directory tensor-parallel,
    /// with HiCache when asked, and never gets the key on its command line:
    /// the node fronts it.
    #[test]
    fn sglang_serves_the_same_directory_fronted_with_optional_hicache() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("qwen3.6-35b-a3b-awq4").unwrap();
        assert!(serves("sglang", &model.engine));
        assert!(!serves("llama-cpp", &model.engine));
        let cfg = engine(
            "capability = \"llm\"\nengine = \"sglang\"\nmodel = \"qwen3.6-35b-a3b-awq4\"\nalias = \"local-default\"\nport = 8080\ngpus = [0, 1]\nargs = { context = 65536, slots = 4, mem-fraction = \"0.85\", host-cache-ratio = \"2.0\" }\n",
        );
        let mut l = launch(&cfg, model, Path::new("/m/awq"), "127.0.0.1", None).unwrap();
        assert_eq!(l.program, PathBuf::from("ah-sglang"));
        let a = l.args.join(" ");
        for want in [
            "--model-path /m/awq",
            "--served-model-name local-default",
            "--tp-size 2",
            "--context-length 65536",
            "--max-running-requests 4",
            "--mem-fraction-static 0.85",
            "--enable-hierarchical-cache --hicache-ratio 2.0",
            "--enable-cache-report",
        ] {
            assert!(a.contains(want), "{want} missing from {a}");
        }
        apply_key(&mut l, "sglang", Path::new("/run/secrets/k"), "s3cret");
        assert!(!l.key_enforced, "SGLang is fronted, not given the key");
        assert!(!l.args.join(" ").contains("s3cret"));
        assert!(!crate::front::engine_supports_key("sglang"));
    }

    /// A Speaches engine serves its `extra-models` beside its model: each gets
    /// its own repository tree in the same offline cache, linked to that
    /// model's verified files (clients name the Whisper model per request).
    #[test]
    fn speaches_links_its_extra_models_into_the_same_cache() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("faster-whisper-large-v3-turbo").unwrap();
        let extra = catalog.get("faster-whisper-large-v3").unwrap();
        let cfg = engine(
            "capability = \"stt\"\nengine = \"speaches\"\nmodel = \"faster-whisper-large-v3-turbo\"\nextra-models = [\"faster-whisper-large-v3\"]\nport = 8771\ngpus = [1]\n",
        );
        let dir = Path::new("/m/turbo");
        let extra_dir = Path::new("/m/large-v3");
        let l =
            launch_with_extras(&cfg, model, dir, &[(extra, extra_dir)], "0.0.0.0", None).unwrap();
        let cache = "/m/turbo/.hf-cache";
        assert!(l.links.contains(&(
            PathBuf::from(format!(
                "{cache}/models--Systran--faster-whisper-large-v3/snapshots/{}/model.bin",
                extra.revision
            )),
            extra_dir.join("model.bin")
        )));
        assert_eq!(l.links.len(), model.files.len() + extra.files.len());
        assert!(l.writes.contains(&(
            PathBuf::from(format!(
                "{cache}/models--Systran--faster-whisper-large-v3/refs/main"
            )),
            extra.revision.clone()
        )));
        assert_eq!(l.writes.len(), 2);
        // Only the main model is warmed up.
        assert_eq!(
            l.warmup_post.as_deref(),
            Some("/api/ps/deepdml/faster-whisper-large-v3-turbo-ct2")
        );
    }

    /// Regression (found by the CPU rehearsal of the voice image in Docker,
    /// 2026-11-29): with no GPU and no driver, Speaches' VAD asked ONNX
    /// Runtime for its CUDA provider and the process died with SIGSEGV. A
    /// CPU engine excludes that provider.
    #[test]
    fn a_cpu_speaches_engine_excludes_the_cuda_provider() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("faster-whisper-tiny").unwrap();
        let cfg = engine(
            "capability = \"stt\"\nengine = \"speaches\"\nmodel = \"faster-whisper-tiny\"\nport = 8771\n",
        );
        let l = launch(&cfg, model, Path::new("/m/tiny"), "127.0.0.1", None).unwrap();
        assert_eq!(l.env["WHISPER__INFERENCE_DEVICE"], "cpu");
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "");
        let excluded: Vec<String> =
            serde_json::from_str(&l.env["UNSTABLE_ORT_OPTS__EXCLUDE_PROVIDERS"]).unwrap();
        assert!(excluded.contains(&"CUDAExecutionProvider".to_string()));
        assert!(excluded.contains(&"TensorrtExecutionProvider".to_string()));
    }

    #[test]
    fn kokoro_reads_its_model_through_a_v1_0_link() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("kokoro-82m-v1.0").unwrap();
        let cfg = engine(
            "capability = \"tts\"\nengine = \"kokoro\"\nmodel = \"kokoro-82m-v1.0\"\nport = 8772\n",
        );
        let dir = Path::new("/m/kokoro-82m-v1.0");
        let l = launch(&cfg, model, dir, "127.0.0.1", None).unwrap();
        assert_eq!(l.links, vec![(dir.join(".kokoro/v1_0"), dir.to_path_buf())]);
        assert_eq!(l.env["MODEL_DIR"], "/m/kokoro-82m-v1.0/.kokoro");
        assert_eq!(l.env["VOICES_DIR"], "/m/kokoro-82m-v1.0/voices");
        assert_eq!(l.env["USE_GPU"], "false");
        assert_eq!(l.env["DEFAULT_VOICE"], "af_heart");
    }

    #[test]
    fn the_key_reaches_llama_and_speaches_but_not_engines_without_auth() {
        let catalog = Catalog::builtin().unwrap();
        let llama = engine(
            "capability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"smollm2-135m-q8\"\nport = 1\n",
        );
        let mut l = launch(
            &llama,
            catalog.get("smollm2-135m-q8").unwrap(),
            Path::new("/m"),
            "0.0.0.0",
            None,
        )
        .unwrap();
        apply_key(&mut l, "llama-cpp", Path::new("/run/secrets/k"), "s");
        assert!(l.args.join(" ").ends_with("--api-key-file /run/secrets/k"));
        assert!(l.key_enforced);
        let talker = engine(
            "capability = \"dialogue\"\nengine = \"voice-talker\"\nmodel = \"minicpm-o-4.5\"\nport = 2\n",
        );
        let mut t = launch(
            &talker,
            catalog.get("minicpm-o-4.5").unwrap(),
            Path::new("/m"),
            "0.0.0.0",
            None,
        )
        .unwrap();
        apply_key(&mut t, "voice-talker", Path::new("/run/secrets/k"), "s");
        assert!(!t.key_enforced);
    }

    #[test]
    fn vllm_omni_launches_qwen3_tts_offline_with_native_key_support() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("qwen3-tts-1.7b-customvoice").unwrap();
        let cfg = engine(
            "capability = \"tts\"\nengine = \"vllm-omni\"\nmodel = \"qwen3-tts-1.7b-customvoice\"\nalias = \"studio-tts\"\nport = 8773\ngpus = [0]\nargs = { gpu-memory-utilization = \"0.45\", slots = 4, voice = \"Ryan\" }\n",
        );
        validate(&cfg).unwrap();
        let mut l = launch(
            &cfg,
            model,
            Path::new("/m/qwen3-tts-1.7b-customvoice"),
            "0.0.0.0",
            None,
        )
        .unwrap();
        assert_eq!(l.program, PathBuf::from("ah-vllm-omni"));
        assert_eq!(l.health_path, "/health");
        assert_eq!(l.env["HF_HUB_OFFLINE"], "1");
        assert_eq!(l.env["TRANSFORMERS_OFFLINE"], "1");
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "0");
        assert_eq!(l.env["DEFAULT_VOICE"], "Ryan");
        let a = l.args.join(" ");
        for want in [
            "serve /m/qwen3-tts-1.7b-customvoice --omni",
            "--served-model-name studio-tts",
            "--host 0.0.0.0 --port 8773",
            "--tensor-parallel-size 1",
            "--gpu-memory-utilization 0.45",
            "--max-num-seqs 4",
        ] {
            assert!(a.contains(want), "missing {want:?} in {a}");
        }
        assert!(crate::front::engine_supports_key("vllm-omni"));
        apply_key(&mut l, "vllm-omni", Path::new("/run/secrets/k"), "s3cret");
        assert_eq!(l.env["VLLM_API_KEY"], "s3cret");
        assert!(l.key_enforced);
        assert!(!l.args.join(" ").contains("s3cret"));
    }

    #[test]
    fn sglang_omni_launches_drama3_with_tp1_default_and_key_fronting() {
        let catalog = Catalog::builtin().unwrap();
        let model = catalog.get("drama-3-int4").unwrap();
        // Even if multiple GPUs are assigned, Drama 3 must default to tp-size=1
        // because TP > 1 corrupts GPTQ weights on Gated DeltaNet layers in sglang 0.5.23.
        let cfg = engine(
            "capability = \"tts\"\nengine = \"sglang-omni\"\nmodel = \"drama-3-int4\"\nport = 8774\ngpus = [0, 1]\nargs = { mem-fraction = \"0.85\", slots = 2 }\n",
        );
        validate(&cfg).unwrap();
        let mut l = launch(&cfg, model, Path::new("/m/drama-3-int4"), "127.0.0.1", None).unwrap();
        assert_eq!(l.program, PathBuf::from("ah-sglang-omni"));
        assert_eq!(l.health_path, "/health");
        assert_eq!(l.env["HF_HUB_OFFLINE"], "1");
        assert_eq!(l.env["TRANSFORMERS_OFFLINE"], "1");
        assert_eq!(l.env["CUDA_VISIBLE_DEVICES"], "0,1");
        let a = l.args.join(" ");
        for want in [
            "serve --model-path /m/drama-3-int4",
            "--served-model-name drama-3-int4",
            "--host 127.0.0.1 --port 8774",
            "--tp-size 1",
            "--mem-fraction-static 0.85",
            "--max-running-requests 2",
        ] {
            assert!(a.contains(want), "missing {want:?} in {a}");
        }
        assert!(!crate::front::engine_supports_key("sglang-omni"));
        apply_key(&mut l, "sglang-omni", Path::new("/run/secrets/k"), "s3cret");
        assert!(!l.key_enforced);
        assert!(!l.args.join(" ").contains("s3cret"));

        // Explicit tp-size override is respected when configured.
        let override_tp = engine(
            "capability = \"tts\"\nengine = \"sglang-omni\"\nmodel = \"drama-3-int4\"\nport = 8774\ngpus = [0, 1]\nargs = { tp-size = 2 }\n",
        );
        let l2 = launch(
            &override_tp,
            model,
            Path::new("/m/drama-3-int4"),
            "127.0.0.1",
            None,
        )
        .unwrap();
        assert!(l2.args.join(" ").contains("--tp-size 2"));
    }
}
