// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Embedding providers for the Semantic Index (SI-AREQ1, SI-AREQ2 and
//! SI-AREQ6 of `specs/Semantic-Index.md`, section "Embedding Providers").
//!
//! A provider turns text into vectors and names the model that did it
//! ([`EmbeddingProvider::model_id`]); the index stores that id and the
//! dimension with every vector and compares only vectors of one model.
//!
//! - [`FastEmbedProvider`]: a local ONNX model run in-process, the default. Its
//!   files are downloaded once into a cache directory.
//! - [`HttpEmbeddingProvider`]: an OpenAI-compatible `/embeddings` endpoint,
//!   such as a self-hosted server on a fleet GPU host. Which endpoint may be
//!   used is decided by the configuration layer that names it, not here
//!   (`[semantic-index] embedding-endpoint` is a trusted-scopes-only key).
//!
//! [`EmbeddingSettings`] describes one of them as data, so the daemon can hand
//! the resolved settings to the process that runs a query.

use crate::{Result, SemanticIndexError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Trait for computing text embeddings.
pub trait EmbeddingProvider: Send + Sync {
    /// The model whose vector space this provider's vectors are in, as
    /// stored with each vector (`local:<model>`, `openai-compatible:<model>`).
    /// Vectors of different ids are never compared.
    fn model_id(&self) -> &str;

    /// Embed a single text string. Returns a vector of f32 values.
    fn embed(&self, text: &str) -> Result<Vec<f32>>;

    /// Batch embed for efficiency during bulk indexing. Returns one vector per
    /// text, in order.
    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;

    /// Dimension of the output vectors.
    fn dimension(&self) -> usize;
}

/// The name of the default local model (`embedding-model` of the spec).
pub const DEFAULT_LOCAL_MODEL: &str = "all-MiniLM-L6-v2";

/// Which provider to build, with everything it needs: the
/// `[semantic-index]` configuration after its trusted-scope rules are applied.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "kebab-case")]
pub enum EmbeddingSettings {
    /// The local ONNX model.
    Local {
        /// A model name ([`DEFAULT_LOCAL_MODEL`], or a fastembed model name or
        /// Hugging Face model code).
        model: String,
        /// Where the model files are kept.
        cache_dir: PathBuf,
        /// ONNX Runtime intra-op threads; `None` uses every core.
        threads: Option<usize>,
    },
    /// An OpenAI-compatible endpoint.
    OpenAiCompatible {
        /// The API base URL; requests go to `<endpoint>/embeddings`.
        endpoint: String,
        /// The model the endpoint is asked for.
        model: String,
        /// The model's vector dimension; every response is checked against it.
        dimension: usize,
        /// The bearer token, when the endpoint needs one.
        api_key: Option<String>,
    },
}

impl std::fmt::Debug for EmbeddingSettings {
    // By hand, so the API key is never printed (logs, panics, `{:?}`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local {
                model,
                cache_dir,
                threads,
            } => f
                .debug_struct("Local")
                .field("model", model)
                .field("cache_dir", cache_dir)
                .field("threads", threads)
                .finish(),
            Self::OpenAiCompatible {
                endpoint,
                model,
                dimension,
                api_key,
            } => f
                .debug_struct("OpenAiCompatible")
                .field("endpoint", endpoint)
                .field("model", model)
                .field("dimension", dimension)
                .field("api_key", &api_key.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

impl EmbeddingSettings {
    /// The local default model, cached under the user's cache directory.
    pub fn local_default() -> Self {
        Self::Local {
            model: DEFAULT_LOCAL_MODEL.to_string(),
            cache_dir: default_model_cache_dir(),
            threads: None,
        }
    }

    /// Build the provider.
    ///
    /// # Errors
    ///
    /// The local model cannot be loaded (download, ONNX Runtime), the crate
    /// was built without the local provider, or the endpoint is not usable
    /// ([`validate_endpoint`]).
    pub fn build(&self) -> Result<Box<dyn EmbeddingProvider>> {
        match self {
            #[cfg(feature = "fastembed")]
            Self::Local {
                model,
                cache_dir,
                threads,
            } => Ok(Box::new(FastEmbedProvider::new(
                model,
                cache_dir.clone(),
                *threads,
            )?)),
            #[cfg(not(feature = "fastembed"))]
            Self::Local { .. } => Err(SemanticIndexError::Other(
                "this build has no local embedding model (the `fastembed` feature is off)".into(),
            )),
            Self::OpenAiCompatible {
                endpoint,
                model,
                dimension,
                api_key,
            } => Ok(Box::new(HttpEmbeddingProvider::new(
                endpoint,
                model,
                *dimension,
                api_key.clone(),
            )?)),
        }
    }
}

/// Where local model files are kept: `<user cache>/agent-harbor/embedding-models`.
/// Never the current directory, which is fastembed's own default and would put
/// the model inside the repository being searched.
pub fn default_model_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("embedding-models")
}

/// Local embedding provider using fastembed (ONNX Runtime).
///
/// The model is downloaded on first use into the given cache directory.
#[cfg(feature = "fastembed")]
pub struct FastEmbedProvider {
    model: std::sync::Mutex<fastembed::TextEmbedding>,
    model_id: String,
    dimension: usize,
}

#[cfg(feature = "fastembed")]
impl FastEmbedProvider {
    /// Load model `name` (see [`resolve_local_model`]) from `cache_dir`,
    /// downloading it there the first time.
    ///
    /// # Errors
    ///
    /// The name is unknown, or the model cannot be downloaded or loaded.
    pub fn new(name: &str, cache_dir: PathBuf, threads: Option<usize>) -> Result<Self> {
        let model = resolve_local_model(name)?;
        let info = fastembed::TextEmbedding::get_model_info(&model)
            .map_err(|e| SemanticIndexError::Other(format!("embedding model {name}: {e}")))?;
        let (model_code, dimension) = (info.model_code.clone(), info.dim);
        // On Windows ONNX Runtime is loaded at run time; load it explicitly so
        // a missing or too-old onnxruntime.dll is an error, not ort's panic.
        crate::onnx_runtime::ensure_loaded()?;
        let mut options = fastembed::TextInitOptions::new(model)
            .with_cache_dir(cache_dir)
            .with_show_download_progress(false);
        if let Some(threads) = threads {
            options = options.with_intra_threads(threads.max(1));
        }
        let model = fastembed::TextEmbedding::try_new(options).map_err(|e| {
            SemanticIndexError::Other(format!("Failed to load embedding model {name}: {e}"))
        })?;
        Ok(Self {
            model: std::sync::Mutex::new(model),
            model_id: format!("local:{model_code}"),
            dimension,
        })
    }

    /// The default model, cached in [`default_model_cache_dir`].
    ///
    /// # Errors
    ///
    /// As [`FastEmbedProvider::new`].
    pub fn default_model() -> Result<Self> {
        Self::new(DEFAULT_LOCAL_MODEL, default_model_cache_dir(), None)
    }
}

/// The fastembed model a configured name means: [`DEFAULT_LOCAL_MODEL`], a
/// fastembed model name (`AllMiniLML6V2`) or a Hugging Face model code
/// (`Qdrant/all-MiniLM-L6-v2-onnx`), ignoring case.
///
/// # Errors
///
/// No supported model has that name.
#[cfg(feature = "fastembed")]
pub fn resolve_local_model(name: &str) -> Result<fastembed::EmbeddingModel> {
    if name.eq_ignore_ascii_case(DEFAULT_LOCAL_MODEL) {
        return Ok(fastembed::EmbeddingModel::AllMiniLML6V2);
    }
    if let Ok(model) = name.parse::<fastembed::EmbeddingModel>() {
        return Ok(model);
    }
    fastembed::TextEmbedding::list_supported_models()
        .into_iter()
        .find(|info| info.model_code.eq_ignore_ascii_case(name))
        .map(|info| info.model)
        .ok_or_else(|| SemanticIndexError::Other(format!("unknown local embedding model: {name}")))
}

#[cfg(feature = "fastembed")]
impl EmbeddingProvider for FastEmbedProvider {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_batch(&[text])?
            .into_iter()
            .next()
            .ok_or_else(|| SemanticIndexError::Other("No embedding result".to_string()))
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut model = self.model.lock().map_err(|e| {
            SemanticIndexError::Other(format!("Embedding model lock poisoned: {e}"))
        })?;
        let texts: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
        model
            .embed(texts, None)
            .map_err(|e| SemanticIndexError::Other(format!("Batch embedding failed: {e}")))
    }

    fn dimension(&self) -> usize {
        self.dimension
    }
}

/// Inputs per request to an HTTP endpoint.
const HTTP_BATCH: usize = 32;

/// An OpenAI-compatible embeddings endpoint
/// (<https://platform.openai.com/docs/api-reference/embeddings/create>),
/// called with `POST <endpoint>/embeddings`, `{"model", "input": [...],
/// "encoding_format": "float"}`, answered with `{"data": [{"index",
/// "embedding"}]}`. vLLM and llama.cpp's `llama-server` serve this route.
///
/// The client is blocking (ureq) because providers are called from the
/// index's synchronous code inside an async runtime, where a client that
/// starts its own runtime would panic.
pub struct HttpEmbeddingProvider {
    agent: ureq::Agent,
    url: String,
    model: String,
    model_id: String,
    dimension: usize,
    api_key: Option<String>,
}

impl HttpEmbeddingProvider {
    /// A provider for `model` at `endpoint`.
    ///
    /// # Errors
    ///
    /// The endpoint is refused by [`validate_endpoint`], or the model or
    /// dimension is empty.
    pub fn new(
        endpoint: &str,
        model: &str,
        dimension: usize,
        api_key: Option<String>,
    ) -> Result<Self> {
        validate_endpoint(endpoint)?;
        if model.trim().is_empty() || dimension == 0 {
            return Err(SemanticIndexError::Other(
                "an embeddings endpoint needs embedding-model and a positive embedding-dim".into(),
            ));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build();
        Ok(Self {
            agent,
            url: format!("{}/embeddings", endpoint.trim_end_matches('/')),
            model: model.to_string(),
            model_id: format!("openai-compatible:{model}"),
            dimension,
            api_key,
        })
    }

    fn request(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Item {
            index: usize,
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct Response {
            data: Vec<Item>,
        }
        let mut request = self.agent.post(&self.url);
        if let Some(key) = &self.api_key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }
        let body = serde_json::json!({
            "model": self.model,
            "input": texts,
            "encoding_format": "float",
        });
        let fail = |what: String| {
            SemanticIndexError::Other(format!("embeddings endpoint {}: {what}", self.url))
        };
        let response: Response = match request.send_json(body) {
            Ok(response) => response.into_json().map_err(|e| fail(format!("bad response: {e}")))?,
            // The body of an error answer is not echoed: it could repeat the
            // request's text. 400, 413 and 422 refuse this input (most often
            // longer than the model accepts), so the index can embed the rest;
            // any other status means the endpoint is not usable.
            Err(ureq::Error::Status(code @ (400 | 413 | 422), _)) => {
                return Err(SemanticIndexError::EmbeddingRejected(format!(
                    "embeddings endpoint {}: HTTP {code}: the input was refused",
                    self.url
                )));
            }
            Err(ureq::Error::Status(code, _)) => return Err(fail(format!("HTTP {code}"))),
            Err(e) => return Err(fail(e.to_string())),
        };
        let mut items = response.data;
        items.sort_by_key(|item| item.index);
        let in_order = items.iter().enumerate().all(|(i, item)| item.index == i);
        if items.len() != texts.len() || !in_order {
            return Err(fail(format!(
                "asked for {} vectors, got {} (indexes not 0..n)",
                texts.len(),
                items.len()
            )));
        }
        if let Some(bad) = items.iter().find(|item| item.embedding.len() != self.dimension) {
            return Err(fail(format!(
                "vector of dimension {}, configured embedding-dim is {}",
                bad.embedding.len(),
                self.dimension
            )));
        }
        Ok(items.into_iter().map(|item| item.embedding).collect())
    }
}

impl EmbeddingProvider for HttpEmbeddingProvider {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        Ok(self.request(&[text])?.remove(0))
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(HTTP_BATCH) {
            vectors.extend(self.request(batch)?);
        }
        Ok(vectors)
    }

    fn dimension(&self) -> usize {
        self.dimension
    }
}

/// Check an embeddings endpoint before any text is sent to it: an `https://`
/// URL, or `http://` to a loopback address (a local server or a tunnel), with
/// no user name, password, query or fragment. A key belongs in
/// `embedding-api-key-env` or `embedding-api-key-file`, never in the URL,
/// where it would be logged.
///
/// # Errors
///
/// The URL is not of that shape.
pub fn validate_endpoint(endpoint: &str) -> Result<()> {
    let refuse = |why: &str| {
        Err(SemanticIndexError::Other(format!(
            "embedding-endpoint {endpoint:?}: {why}"
        )))
    };
    let Ok(url) = url::Url::parse(endpoint) else {
        return refuse("not a URL");
    };
    if !url.username().is_empty() || url.password().is_some() {
        return refuse("credentials in the URL; use embedding-api-key-env or -file");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return refuse("a query or fragment is not allowed");
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return refuse("no host"),
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => refuse("plain http is allowed only to a loopback address"),
        _ => refuse("the scheme must be https"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_are_https_or_loopback_http_without_secrets() {
        for ok in [
            "https://gpu-server-001.example/v1",
            "http://127.0.0.1:8080/v1",
            "http://localhost:8080",
            "http://[::1]:9000/v1",
        ] {
            assert!(validate_endpoint(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://gpu-server-001.example/v1",
            "https://user:pw@host/v1",
            "https://host/v1?key=1",
            "https://host/v1#x",
            "ftp://host/v1",
            "not a url",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_api_key_is_never_printed() {
        let settings = EmbeddingSettings::OpenAiCompatible {
            endpoint: "https://host/v1".into(),
            model: "m".into(),
            dimension: 8,
            api_key: Some("sk-very-secret".into()),
        };
        let shown = format!("{settings:?}");
        assert!(!shown.contains("sk-very-secret"), "{shown}");
        assert!(shown.contains("<redacted>"));
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = EmbeddingSettings::local_default();
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"provider\":\"local\""), "{json}");
        assert_eq!(
            serde_json::from_str::<EmbeddingSettings>(&json).unwrap(),
            settings
        );
    }

    #[cfg(feature = "fastembed")]
    #[test]
    fn local_model_names_resolve() {
        use fastembed::EmbeddingModel as M;
        assert_eq!(
            resolve_local_model("all-MiniLM-L6-v2").unwrap(),
            M::AllMiniLML6V2
        );
        assert_eq!(
            resolve_local_model("ALLMINILML6V2").unwrap(),
            M::AllMiniLML6V2
        );
        assert_eq!(
            resolve_local_model("Qdrant/all-MiniLM-L6-v2-onnx").unwrap(),
            M::AllMiniLML6V2
        );
        assert!(resolve_local_model("no-such-model").is_err());
    }
}
