# Agent Harbor Inference Node

<!-- cspell:words Speaches Kokoro MiniCPM llama GGUF CUDA cuBLAS cudnn nvtrust Piper faster-whisper ctranslate2 onnxruntime ubatch unquantized Qwen SGLang vLLM CustomVoice GPTQ HeartMuLa TangoFlux MMAudio integ -->

**Status:** _Approved 2026-11-27 by ZK (inference-node q2, §5.1; amended the same day for the image design agreed with BPP, in that question's addendum; generalised 2026-11-30, approved by ZK (inference-node q18, q19))._
**Plan:** [2026-11-27-Inference-Node.milestones.org](../milestones/2026-11-27-Inference-Node.milestones.org).

## Overview

The inference node serves models on a GPU host for Agent Harbor:

- a shared default LLM;
- embeddings;
- speech-to-text;
- text-to-speech;
- generative music and sound effects (`music`, `sfx`) for video production studios;
- the speech-to-speech talker.

It composes upstream engines behind one control and health API, and it manages the model files those engines load:

- llama.cpp, vLLM, and SGLang;
- faster-whisper through Speaches;
- Kokoro, vLLM-Omni (Qwen3-TTS), and SGLang-Omni (Fish Audio Drama 3);
- ACE-Step v1.5/XL (MIT), HeartMuLa (Apache-2.0), and Stable Audio Open (Stability AI Community License) for commercial-safe music and SFX;
- MiniCPM-o, in Agent Harbor's talker server.

It does **not** implement an inference engine. The engines stay replaceable.

Agent Harbor also works with inference stacks it does not ship: Ollama, vLLM, LocalAI, a cloud endpoint. It pairs with them by URL, per capability ([External inference stacks](#external-inference-stacks)).

Its first deployments replace hand-run inference services on existing GPU hosts: an LLM server on one host, voice containers on another. Each deployment's hosts, models and tuned values live in that deployment's own configuration (its infra or dotfiles), not in this spec; the migration plan is in the milestones.

It is also the inference workload that AgentHarborOS's privacy-preserving inference builds on ([AgentHarborOS](#agentharboros)).

## Purposes

These are the documented consumers. The node adds no purpose of its own.

| Purpose                                | Consumer                                                 | Spec                                                                                     |
| -------------------------------------- | -------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| A shared default LLM under one alias   | `llm-api-proxy` backends, agents, voice brain and judges | [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)                                               |
| Talker, speech-to-text, text-to-speech | the voice channel                                        | [Voice-Channel.md](Voice-Channel.md), [Voice-Backend-System.md](Voice-Backend-System.md) |
| Self-hosted models for restricted data | sensitive data sources                                   | [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) SDS-AREQ3                         |
| Embeddings on a GPU host               | the semantic index                                       | [Semantic-Index.md](Semantic-Index.md) SI-AREQ2                                          |
| Privacy-preserving inference           | AgentHarborOS                                            | platform `specs/AgentHarborOS-Privacy-Preserving-Inference.md` (proposed)                |
| A local safety classifier              | the voice apps' child-safety output gate                 | [Voice-Apps.md](Voice-Apps.md) § Child Audiences, item d                                 |

_The safety-classifier row: approved 2026-12-01 by ZK (inference-node q25)._ Its catalog model is `qwen3guard-gen-0.6b-q8` (Qwen3Guard-Gen 0.6B, Q8_0 GGUF, about 0.8 GB).

## Why not an off-the-shelf server

Off-the-shelf servers do the engine part well, and the node uses them as engines. None of them is the node:

| Server           | What it gives                                                                           | What it lacks for Agent Harbor                                                                                                                                                                                                                                                                                                                                             |
| ---------------- | --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| llama.cpp server | OpenAI-compatible LLM serving, GGUF, quantised KV cache, many slots, `/props`, `/slots` | Text (and vision) only; one model per process; no speech; no policy for sharing a GPU                                                                                                                                                                                                                                                                                      |
| Ollama           | One-command model pulls; OpenAI-compatible; wraps llama.cpp                             | Its llama.cpp fork lags upstream, which matters for new architectures. It hides flags we rely on (layer split, K/V quantisation, slots × context, batch sizes). It has its own model registry rather than a pinned catalog. Its CUDA build is also larger: 2.6 GiB, against llama.cpp's 1.3 GiB (measured by BPP, 2026-11-27). No speech, no CPU or GPU co-tenancy control |
| vLLM, SGLang     | Highest throughput, continuous batching                                                 | Memory-hungry on 24 GB cards. Their omni variants publish no single-24 GB layout for MiniCPM-o                                                                                                                                                                                                                                                                             |
| TGI              | Production LLM serving                                                                  | LLM only; no speech                                                                                                                                                                                                                                                                                                                                                        |
| LocalAI          | The closest all-in-one: llama.cpp, Whisper and TTS behind one OpenAI-compatible API     | No speech-to-speech talker and no Realtime session protocol. Its own gallery and pinning model. Nothing for GPU sharing with CI, CPU weight or hub registration                                                                                                                                                                                                            |

What the node adds, and none of them provides:

1. **The talker on one 24 GB card**, with the Realtime-subset session protocol of [Voice-Channel.md](Voice-Channel.md).
2. **Streaming speech-to-text and text-to-speech next to the LLM**, under one health contract.
3. **Pinned engines and pinned weights**, as the first step towards an attested build: every engine build and every model file is named by revision and sha256.
4. **Health that reports revisions:** engine build, model digest, source digest and settings, per capability.
5. **A GPU plan** across engines.

   One deployment's 2026-10-20 incident shows why. Two independently deployed services shared one GPU, and the LLM restarted about 250 times an hour for eleven days.

6. **CPU weighting against co-located CI.** On CI-loaded GPU hosts, a higher CPU weight measurably cut speech-to-text latency and talker stalls.
7. **Model management:** download, verification, cache and pruning from one catalog.
8. **Hub registration** under the host's existing executor device identity.
9. **Measurement hooks:** one load endpoint that benchmarks read.

If an off-the-shelf server grows these, the node runs it as an engine. Nothing in this spec depends on a particular engine.

## Authoritative Requirements

<!-- provenance: developer -->

Namespace `IN`. IN-AREQ1 to IN-AREQ11 record the operator's direction of 2026-11-27 and his answers to questions 1 and 2 of the same day (Q1: discovery, overridable by configuration; Q2: composition with model management; Q10: Nix derivations now, reprobuild recipes later). _Approved 2026-11-27 by ZK._

### IN-AREQ1: The node composes upstream engines and does not implement one `[status:approved]`

**Outcome.** Each capability is served by an upstream engine that the node starts, supervises and reports on:

- llama.cpp, vLLM, and SGLang for the LLM and embeddings;
- Speaches (faster-whisper) for speech-to-text;
- Kokoro, vLLM-Omni (Qwen3-TTS 1.7B CustomVoice), and SGLang-Omni (Fish Audio Drama 3, defaulting to `tp-size = 1` because TP > 1 corrupts GPTQ weights on Gated DeltaNet layers in sglang 0.5.23) for text-to-speech, all behind the same `openai-audio-speech` protocol (`/v1/audio/speech`), plus optional Piper in its own process;
- ACE-Step v1.5/XL (MIT), HeartMuLa (Apache-2.0), and Stable Audio Open (Stability AI Community License, gated under IN-AREQ13) for generative music (`POST /v1/audio/music`) and sound effects (`POST /v1/audio/sfx`), returning lossless `48 kHz` audio (`.flac` or `.wav`);
- the talker server for speech-to-speech.

Replacing an engine changes the node's configuration and catalog, not its API.

**Why.** The operator chose composition (2026-11-27, Q2). The engines are better maintained upstream than any rewrite would be.

**Observed by.** A test that runs the node with a fixture engine in place of each real one and gets the same `/v1/node` shape.

### IN-AREQ2: Every engine build and every model file is pinned `[status:approved]`

**Outcome.** The catalog names each model by source, immutable revision, file, size and sha256. Each engine is named by its package revision. A file whose digest does not match is never served: the node reports the mismatch and the capability is down.

**Why.** Hand-run LLM services typically fetch weights from a moving branch, so two hosts can serve different weights under one alias. Pinning is also the precondition for attested inference ([AgentHarborOS](#agentharboros)).

**Observed by.** A test that corrupts one byte of a cached model and checks that the capability reports `digest-mismatch` and does not start.

### IN-AREQ3: The node manages its model files `[status:approved]`

**Outcome.** Model files are managed through the node from its catalog. It can:

- download them, resumable, from the source named in the catalog or from a configured mirror;
- verify them by size and sha256;
- cache them under one directory (a volume in the Docker image);
- list them with their state: `absent`, `downloading`, `verified`, `digest-mismatch`, `in-use`;
- prune files that no enabled capability uses.

It does this through `ah inference-node models list|pull|verify|prune` and the same operations under `/v1/node/models`. Pruning never removes a file a running engine has open. A pull of an enabled model happens before its engine starts, and the engine waits for it.

**Why.** The operator added model management to the node's scope ("we may also have features for managing model downloads and the like", 2026-11-27, Q2). Today this is a shell script in infra and the PoC deploy scripts.

**Observed by.** Integration tests against a local HTTP fixture source:

- resume after an interrupted download;
- reject a wrong digest;
- refuse to prune an in-use file;
- check the list states.

### IN-AREQ4: `GET /v1/node` describes what the node serves `[status:approved]`

**Outcome.** The manifest lists:

- each enabled capability (`llm`, `embeddings`, `stt`, `tts`, `music`, `sfx`, `dialogue`);
- its protocol (`openai-chat`, `openai-embeddings`, `openai-audio-transcriptions`, `openai-audio-speech`, `ah-audio-music`, `ah-audio-sfx`, `realtime-ws`) and its URL;
- its models, with id, digest and engine revision;
- its limits: context per slot, slots, languages, voices, sample rates and the talker's context;
- the node's version and the revision of its configuration.

The schema is versioned: `agent-harbor.inference-node.manifest.v1`.

**Why.** The operator chose discovery (Q1 (b)).

**Observed by.** A schema test, and a test that the manifest of a running node matches the engines it started.

### IN-AREQ5: Configuration can supply everything discovery reports, and wins `[status:approved]`

**Outcome.** Any field of the manifest can also be set in configuration on any backend URL that Agent Harbor reaches:

- capabilities;
- protocol;
- models;
- limits.

Agent Harbor reads `/v1/node` when the endpoint exists and fills in only what configuration leaves unset. Where both are present, configuration wins, and a disagreement is reported once as a warning that names both values. A stack without a discovery endpoint is configured fully by hand and works the same way.

A backend entry names either the node's control URL or an engine's own URL. Agent Harbor reads `/v1/node` at the configured URL. When that is a node's control URL, the manifest is there, and Agent Harbor reaches the capability on the port and path the manifest gives for it. When the entry names an engine directly, no manifest answers there, and the entry is used as configured, with no discovery.

_Approved 2026-12-07 by ZK (inference-node IN-AREQ5): this paragraph, and the design moved here from the plan the same day (the key check per connection, one key per node, the talker's `/health` fields, the cache budgets, the vLLM and SGLang build, the proxy's discovery and usage pass-through, the classifier's model, the talker's move)._

**Why.** The operator: "(b), but what discovery would discover can also be pre-configured in configuration" (2026-11-27, Q1).

**Observed by.** Tests that cover three cases:

- a fully configured backend with no discovery endpoint;
- a partly configured backend filled in by discovery;
- a conflicting value, where configuration wins and the warning is printed once.

### IN-AREQ6: Health and load report revisions and occupancy `[status:approved]`

**Outcome.** `GET /health` aggregates the engines. For each one it reports:

- status;
- engine revision;
- model digests;
- the digest of its settings.

For the talker it also reports its source digest; the talker's own `/health` carries these as `sources` and `settings`. `GET /v1/node/load` reports:

- busy slots and clients per capability;
- host load1;
- per-GPU utilisation and memory.

**Why.** The voice benchmarks already record the talker's revision digests with every run, and they need host load and occupancy before a run is valid.

**Observed by.** A test that changes one setting and sees the settings digest change, and a test of the load fields against a fixture `nvidia-smi`.

### IN-AREQ7: The GPU plan is configuration, and the node keeps to it `[status:approved]`

**Outcome.** Configuration assigns each engine a GPU set and a memory budget. Each engine sees only its GPUs. At start, an engine whose GPUs hold more foreign memory than its budget allows does not start, and the node says which process holds what. All GPU queries are restricted to the engine's own set.

**Why.** Today the LLM sizes itself, splits and preflights across every GPU, so it cannot share a host with a workload on the other card.

**Observed by.** Tests against fixture GPU inventories: an engine confined to GPU 0 ignores GPU 1's use, and a foreign holder on its own card blocks its start with a message naming the holder.

### IN-AREQ8: Each engine runs with a configured CPU weight and priority `[status:approved]`

**Outcome.** Each engine has a CPU weight and a nice value in configuration. The defaults follow measurements on CI-loaded GPU hosts:

| Engine                         | CPU weight | Nice |
| ------------------------------ | ---------- | ---- |
| Talker                         | 8192       | −20  |
| Speech-to-text, text-to-speech | 8192       | 0    |
| LLM                            | 1024       | 0    |

**Why.** On hosts shared with CI, the measured gains were STT 0.5–0.8 s → 0.3–0.4 s, and talker stalls 15 → 4.

**Observed by.** A NixOS VM test that reads each engine's cgroup `cpu.weight` and nice value.

### IN-AREQ9: A node reachable from the network requires a key `[status:approved]`

**Outcome.** When the node listens on a non-loopback address, every endpoint requires a bearer key, the talker's WebSocket included. The key comes from a credential file (for example an agenix secret on NixOS, a Docker secret or environment variable in the image), never from the command line.

**Why.** Today nothing on the GPU servers authenticates its clients.

**Observed by.** Tests: a request without the key is refused on every endpoint, and a loopback-only node accepts requests without one.

### IN-AREQ10: The node ships as a NixOS module and as Docker images built from the same recipes `[status:approved]`

**Outcome.** One set of package recipes builds:

- the engines;
- the node binary;
- the NixOS module;
- the Docker images (in the image design shared with the hub and proxy images, [Packaging.md](Packaging.md));
- later, the AgentHarborOS inference profile.

Every use of the image is a one-line `docker run`, documented with the GPU flags.

**Why.** The operator: "Ideally, the inference node images are build from the same recipes that build AgentHarborOS, which in turn is build from ReproOS modules and packages" (2026-11-27, Q4).

**Observed by.** A check that the image's engine store paths equal the NixOS module's for the same revision, and a CI smoke test of each documented one-liner on a CPU fixture profile. Each GPU variant also passes the closure test of its approved NVIDIA licence check (§ Packaging and build, "NVIDIA licences"; `llm`, `voice` and `all` approved 2026-11-29). An image carrying vLLM or SGLang also proves that it holds none of the NVIDIA toolchain wheels the node fetches on first start, and its first start without the licence acceptance is refused with the flag named (Q36 (b), approved 2026-11-29).

### IN-AREQ11: The node can enroll with a hub `[status:approved]`

**Outcome.** A node may enroll with a hub under the device identity of [Executor-Enrollment.md](Executor-Enrollment.md) and advertise its manifest. Clients can then find the node through the hub instead of by a configured URL.

**Why.** Enrolled GPU executors already hold hub device credentials. Discovery through the hub removes per-client URLs.

**Observed by.** A hub integration test in which a node enrolls and its capabilities appear in the hub's device listing.

### IN-AREQ12: Prefix caching matches the hosted providers `[status:approved]`

_Approved 2026-11-29 by ZK (inference-node q10, Q25)._

**Outcome.**

- **Automatic reuse:** a request whose prompt starts with a prefix the node has processed recently, for the same tenant, reuses that prefix instead of recomputing it. The time to first token for the cached part is at most a tenth of recomputing it.
- **Cheap forks:** many sessions may branch from one prefix at once.
- **Tiers:** a prefix evicted from the GPU moves to host RAM, then to disk, within configured budgets (proposed defaults per node: 32 GiB of RAM and 200 GiB of disk). A later match reloads it whenever reloading is faster than recomputing.
- **API:**
  - automatic caching, like OpenAI's;
  - explicit caching with a TTL, like Anthropic's `cache_control` breakpoints and Gemini's `cachedContents`: a handle a client can fork from;
  - usage reports cached-read and cache-write tokens in each API's own fields (`prompt_tokens_details.cached_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`), and `llm-api-proxy` passes those fields through unchanged.
- **Isolation:**
  - every cache entry belongs to one namespace, which the node or proxy derives from the authenticated tenant, never from the request;
  - no hit, cached-token count or timing difference crosses namespaces;
  - a private-inference mode gives each request its own namespace.

**Why.** The operator: "Our inference node needs to be able to offer similar caching to the production-grade providers" (2026-11-29). Agents fork sessions from long shared prefixes all the time, and AgentHarborOS's private inference must not leak through the cache.

**Observed by.** A benchmark of three things, against the recompute baseline:

- a fan-out of forks from one prefix;
- an evict-and-reload cycle through RAM and disk;
- an isolation test: a second tenant sees zero cached tokens and no time-to-first-token gap on the first tenant's prefix.

**Engines (operator, 2026-11-29, Q29; _approved 2026-11-29 by ZK (inference-node q14)_).** The node serves `llm` with llama.cpp, vLLM and SGLang behind one engine interface. vLLM and SGLang are built with uv2nix like the other Python engines (§ Packaging and build), and serve a 4-bit safetensors build of a model, tensor-parallel across the engine's GPUs. **Each GPU class's default engine is chosen by measurement**, and recorded with its numbers.

- On 24 GB Ampere cards (for example the RTX 3090), llama.cpp is the default. It serves 8 concurrent 256K-context sessions where vLLM serves 3–4 (metacraft-labs/infra `docs/llm-self-hosting.md`, 2026-07).
- Every engine meets this requirement:
  - vLLM and SGLang natively, with hybrid-model caching still marked experimental upstream;
  - llama.cpp through the Agent Harbor patch series ([§ The llama.cpp patch series](#the-llamacpp-patch-series)).
- vLLM's and SGLang's CUDA kernels pass a licence check before any image with them is pushed publicly, as the voice engines' wheels did.
- Hybrid models need more than a KV prefix. In such a model (for example Qwen3.6-35B-A3B, where 10 of 40 layers use full attention and 30 use linear attention), the linear layers carry a fixed recurrent state that can't be cut back, so a cached prefix also needs a snapshot of that state at its end.

### IN-AREQ13: Fail-closed commercial license gate for public / multi-tenant hosting `[status:proposed]`

**Outcome.**

- Catalog entries (`catalog.toml`) carry optional hosting-license metadata alongside `license`:
  - `public_hosting_requires_license = true` (default `false` for permissive SPDX licenses such as `Apache-2.0` and `MIT`);
  - `attribution = "<notice>"` (optional, e.g. `"Built with Fish Audio"` for Fish Audio Drama 3).
- Node configuration declares `exposure = "internal" | "public"` (default `"internal"`).
- When `exposure = "public"` (production multi-tenant hosting), any enabled model whose catalog entry sets `public_hosting_requires_license = true` **must** have a matching, non-expired commercial license attestation configured (`[[inference-node.commercial_licenses]]` with `model_id`, `agreement_ref`, `licensee`, `expires_at` RFC-3339 date or timestamp, and `license_file` pointing to a readable, non-empty vaulted license artifact). Otherwise the node **refuses to start that engine**, reporting capability state `license-required` in `GET /v1/node` and `GET /health` (and failing strict license validation).
- `GET /v1/node` exposes `public_hosting_allowed: bool`, `license: String`, and `attribution: Option<String>` on every advertised model so Hub and platform routers refuse to route public customer traffic to any model with `public_hosting_allowed == false`, and downstream consumers (such as video production studios) automatically inject required attribution.
- **Commercial audio-generation gate (`music` and `sfx`):** For generative `music` (`POST /v1/audio/music`) and `sfx` (`POST /v1/audio/sfx`) capabilities, the catalog admits commercially safe open-weight backends — **ACE-Step v1.5/XL** (`MIT`, `public_hosting_requires_license = false`), **HeartMuLa** (`Apache-2.0`, `public_hosting_requires_license = false`), and **Stable Audio Open** (`Stability-AI-Community`, `public_hosting_requires_license = true` so public/SaaS multi-tenant hosting requires a valid commercial license attestation). Non-commercial `CC-BY-NC*` checkpoints (such as TangoFlux or MMAudio) carry `commercial_allowed = false` / `public_hosting_requires_license = true` without commercial attestation eligibility and are **explicitly forbidden** in commercial and `exposure = "public"` profiles (refused fail-closed with `state = "license-required"`).

**Why.** Community-licensed weights (such as Fish Audio Drama 3 under Fish Audio Community License v1.0) may be permitted for internal use while requiring a separate commercial license before being exposed as a multi-tenant hosted service to third parties. Enforcing the gate fail-closed in the node and advertising `public_hosting_allowed` in `/v1/node` ensures misconfiguration can never expose an unlicensed model to public traffic, while permissive models (such as Qwen3-TTS 1.7B CustomVoice and Kokoro-82M under Apache-2.0) serve public multi-tenant deployments without friction.

**Observed by.** Unit and integration tests proving that:

- `exposure = "public"` blocks a model with `public_hosting_requires_license = true` when no license record is configured, when the record is expired, or when `license_file` is missing/empty (engine never starts; `GET /v1/node` reports `state = "license-required"` and `public_hosting_allowed = false`);
- `exposure = "public"` allows the same model once a valid, non-expired commercial license record with a readable non-empty `license_file` is provided (`public_hosting_allowed = true`);
- `exposure = "internal"` allows the model without a commercial license while still reporting `public_hosting_allowed = false` and its `attribution` in `GET /v1/node`;
- permissive models (`public_hosting_requires_license = false`) are allowed in both `internal` and `public` modes with `public_hosting_allowed = true`.

## External inference stacks

Agent Harbor pairs with an inference stack it does not ship by URL, per capability. No stack-wide backend trait exists. The extension points are the per-capability registries Agent Harbor already has:

| Capability                     | Where it is configured                                                                         | Implementation              |
| ------------------------------ | ---------------------------------------------------------------------------------------------- | --------------------------- |
| LLM                            | `[[llm-provider]] base-url` ([Configuration.md](Configuration.md)); `llm-api-proxy --backends` | existing                    |
| Embeddings                     | the semantic index's endpoint ([Semantic-Index.md](Semantic-Index.md))                         | existing                    |
| Speech-to-text, text-to-speech | `[[voice.backends.asr]]` / `[[voice.backends.tts]]` with `kind = "openai-audio-http"`, `url`   | **new** `ah-voice` backends |
| Talker                         | `[[voice.backends.dialogue]]` with `kind = "realtime-ws"`, `url`                               | **new** `ah-voice` backend  |

Each of these entries accepts the manifest fields of IN-AREQ4 as configuration (IN-AREQ5). `llm-api-proxy` may read a node backend's `/v1/node` the same way; it is optional there, because the proxy's backends are already configured with what it needs. An inference node is configured with its URL alone. Ollama, vLLM or LocalAI is configured with its URL plus whatever it cannot report. A stack without a talker simply has no `dialogue` entry.

A stack-wide trait was considered and rejected (operator, 2026-11-27, Q1). It would have duplicated the LLM proxy's registry and the voice registry, while abstracting over nothing but URLs.

## Components

| Component       | Engine or code                                                                                                               | Exposed as                                                                       | Default port |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ------------ |
| LLM, embeddings | llama.cpp `llama-server`                                                                                                     | OpenAI `/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`, `/v1/models` | 8080         |
| Speech-to-text  | Speaches (faster-whisper)                                                                                                    | OpenAI `/v1/audio/transcriptions`                                                | 8771         |
| Text-to-speech  | Kokoro-FastAPI, vLLM-Omni (Qwen3-TTS), SGLang-Omni (Fish Audio Drama 3); Piper as a separate process (its engine is GPL-3.0) | OpenAI `/v1/audio/speech`                                                        | 8772         |
| Music           | ACE-Step v1.5/XL (MIT), HeartMuLa (Apache-2.0), Stable Audio Open (Community License, IN-AREQ13)                             | `POST /v1/audio/music` (`prompt`, `seed`, `duration_s`, `format`)                | 8777         |
| Sound effects   | Stable Audio Open (Community License, IN-AREQ13) and commercial-safe open-weight SFX backends                                | `POST /v1/audio/sfx` (`prompt`, `seed`, `duration_s`, `format`)                  | 8778         |
| Talker          | Agent Harbor's talker server (MiniCPM-o 4.5)                                                                                 | `/v1/realtime` WebSocket                                                         | 8770         |
| Control         | `ah inference-node`                                                                                                          | `/v1/node`, `/v1/node/models`, `/v1/node/load`, `/health`                        | 8769         |

The ports are today's, so that consumers need no change during the migration. A single front port with path routing is future work.

## Configuration

An example for one host with two 24 GB cards. The model, alias, memory budget and context sizes are that deployment's choices, set in its own configuration; they are not defaults.

```toml
[inference-node]
listen = "0.0.0.0"
api-key-file = "/run/agenix/inference-node-key"
models-dir = "/var/lib/ah-inference/models"
catalog = "builtin"           # or a path to a catalog file

[[inference-node.engine]]
capability = "llm"
engine = "llama-cpp"
model = "qwen3.6-35b-a3b-q4"
alias = "local-default"
gpus = [0, 1]
gpu-memory-budget-mib = 23500
cpu-weight = 1024
args = { context-per-slot = 262144, slots = 8, ubatch = 512, batch = 512, split = "layer", kv-type = "q8_0" }

[[inference-node.engine]]
capability = "dialogue"
engine = "voice-talker"
model = "minicpm-o-4.5"
gpus = [0]
cpu-weight = 8192
nice = -20
```

**vLLM and SGLang share models.** Both load a Hugging Face safetensors directory, so a catalog model listed for one is served by the other too, with one download for both. SGLang takes an API key only on its command line, where any local user could read it, so it gets none; vLLM gets the key in its environment (`VLLM_API_KEY`).

**Every engine sits behind the node's key check.** An engine's own key check does not cover all of its endpoints: llama-server answers `/health`, `/v1/health`, `/models` and `/v1/models` without its `--api-key`, and vLLM checks `VLLM_API_KEY` only on its `/v1` routes. The talker, Kokoro and SGLang check no key at all. So on a node reachable from the network, every engine binds to loopback on an internal port (its port + 10000), and the node's key-checking front listens on the engine's public port (IN-AREQ9). The front checks the key on the first request of each connection: without it, the front answers HTTP 401 with `WWW-Authenticate: Bearer` and closes the connection before anything reaches the engine. With it, the front passes that connection through byte for byte, keep-alive requests and WebSocket upgrades included; the connection has authenticated. An engine that can check the key itself is also given it, as a second check (llama-server `--api-key-file`, Speaches `API_KEY`, vLLM `VLLM_API_KEY`). Each node has its own key (operator, 2026-12-01, inference-node question 34 (a)).

**One engine, several models.** Each engine loads one catalog model (`model`). An engine that loads a model per request may also serve `extra-models` on the same port, and today only Speaches does: clients name the Whisper model in each request, and a deployment may list several. Each extra model is pulled, verified and leased like `model`, and only `model` is warmed up.

## Packaging and build

**Recipes.** IN-AREQ10 requires the image, the NixOS module and the AgentHarborOS profile to share recipes. That chain depends on two things that do not exist yet:

- reprobuild recipes for inference engines (`reprobuild-packages` has none; reprobuild-pm `Reprobuild-LLM-Server-Packages` plans them);
- an Agent Harbor build on reprobuild.

Until both exist, the engines are Nix derivations in the product repository, and the image is built from those same derivations with `dockerTools.streamLayeredImage`. That way one engine store path is one image layer, shared by every image that contains it. The recipes move to reprobuild when both prerequisites land; the move changes no requirement here.

### The llama.cpp patch series

_Approved 2026-11-29 by ZK (inference-node q12 and q14, Q29–Q31)._

Shared prefix caching for llama.cpp (IN-AREQ12) is developed as a patch series on upstream llama.cpp, in agent-harbor `upstream-patches/llama.cpp-*/`, with one prepared bundle per future upstream PR:

1. cache namespaces;
2. a disk tier for the prompt cache;
3. cross-slot prefix sharing with `seq_cp`;
4. hybrid sharing from context checkpoints.

- **The node's llama.cpp** is the pinned upstream release plus that series, built by the node's Nix recipes. It is a known, temporary exception to "fix the defect where it lives", with upstreaming as the plan.
- **Open upstream PRs** (ours or others') may be carried as pinned patches. Each is dropped when it merges.
- **Rebase cadence:** onto each upstream release the node adopts, at least monthly. A rebase that breaks the series' tests blocks the pin move, not the series.
- **Owner:** the inference-node campaign. Each bundle follows metacraft-dev-guidelines `policies/preparing-prs-for-internal-review.md`: the agent prepares the bundle (`bundle.toml`, `PR.md`, the format-patch series with its tests, cut on a recorded upstream base), a reviewer approves it, and the operator submits it with `scripts/submit-prepared-pr`. Agents never open anything upstream.
- **Upstream bug reports** go under `upstream-bugs/` with a minimal reproduction and a draft `ISSUE.md`, submitted the same way.

### Fixes carried for the other engines

_Approved 2026-11-30 by ZK (inference-node q19)._

A defect in another pinned engine (vLLM, SGLang, Speaches, Kokoro-FastAPI) that keeps a catalog model from loading or serving correctly may be fixed by a patch the node's recipe applies to the pinned release. The same exception and rules as the llama.cpp series apply:

- **A test that fails without the patch.** It runs without a GPU where the defect allows, in the engines' build checks.
- **Upstreaming.** When upstream has already merged a fix, the patch is that commit backported onto the pinned release. Otherwise it is prepared as a bundle under `upstream-patches/<engine>-*/`, submitted only as that section describes.
- **Dropped** when the pinned release carries the fix.

For example, SGLang 0.5.23 quantizes a fused layer whose shards an AWQ checkpoint keeps unquantized, so those weights never load (agent-harbor issue 2026-11-30). Upstream fixed it after that release, so the node carries the upstream commit.

**Python engines.** Speaches, Kokoro-FastAPI and the talker are built with uv2nix, each from its own `uv.lock`, so each runs exactly the versions its upstream locked, pinned by hash (operator, 2026-11-29, inference-node question 7 (a)). The flake gains three inputs for this: `pyproject-nix`, `uv2nix` and `pyproject-build-systems`. Binary wheels are preferred, as upstream's images install them. A wheel that expects a non-CUDA library from the host gets it from nixpkgs. Every CUDA library comes from PyTorch's `nvidia-*` wheels, Speaches' included, so the image carries one copy of each. libcuda stays the driver's: the driver directories of NixOS, the NVIDIA container toolkit and common distributions are appended to each CUDA wheel's RUNPATH, because these libraries are loaded through it. The talker's own `uv.lock` is its local MLX environment, so its CUDA environment is locked beside the node's recipes: its GPU requirements plus the PyTorch release its GPU image's base provides. That lock moves with the talker when the talker moves.

**Image.** The node is the `ghcr.io/agent-harbor/inference-node` image of the server role images in [Packaging.md](Packaging.md), next to `hub` and `llm-proxy`. It follows that section's rules, with these declared variations (agreed with BPP, 2026-11-27):

- **Variants.** One repository with the variants `cpu`, `llm`, `voice` and `all`.
  - Every tag names its variant as its last `-` component: `X.Y.Z-llm`, `X.Y-llm`, `latest-llm`, `X.Y.Z-rc1-llm`, `next-llm`.
  - There is no bare tag, so that nobody pulls the 10-12 GB `all` variant by accident.
  - The variants share layers, so pulling a second variant costs only the difference.
- **Contents.** The image holds a Nix closure of runtime outputs: glibc, the CUDA user-space libraries, Python and the engines. It is not limited to static binaries.
  - `ah-inference-node` is the module's derivation, byte for byte.
  - A closure test refuses build-time references: compilers, binutils, headers, `-dev` outputs, `cuda_nvcc`.
  - `maxLayers` is 120, and a test checks that cuBLAS, cuDNN and PyTorch each have their own layer and that no layer exceeds the registry's limit.
- **Architectures.** The GPU variants are `linux/amd64` only. `cpu` may add `linux/arm64` later.
- **Runtime.**
  - uid 65532, no capability.
  - `--tmpfs /tmp:exec,size=2g` (_approved 2026-11-29 by ZK (inference-node q14)_) for Python and PyTorch caches. Docker's default tmpfs is 64 MiB and `noexec`, and the voice engines' phonemizer loads a private copy of libespeak-ng from a temp directory, which `noexec` refuses (found by the voice image's CPU rehearsal, 2026-11-29).
  - The talker's priority comes from `--cpu-shares`; `--cap-add SYS_NICE` is documented as optional tuning only.
  - The key is mounted at `/run/secrets/inference-node-key`.
  - `HEALTHCHECK` runs `ah-inference-node healthcheck`.
  - State and models live in `/var/lib/ah-inference`.
- **NVIDIA licences.** No GPU variant is pushed publicly until the operator approves a licence check for it that shows four things:
  - every CUDA or cuDNN file in the closure is a runtime file the CUDA EULA's Attachment A or the cuDNN supplement lists as distributable, or is open source (NCCL);
  - the image is an application with material additional functionality, not a stand-alone redistribution of the SDK;
  - PyTorch's bundled `nvidia-*` wheels' own licences are honoured;
  - NVIDIA's notices are in the image and every NVIDIA component is in the SBOM.

  **`llm`:** _approved 2026-11-29 by ZK (inference-node q5, Q18 (a))._ The image bundles only NVIDIA's shared runtime libraries (`libcudart`, `libcublas`, `libcublasLt`; `libnvblas` is also allowed), with the CUDA EULA, a NOTICE and a CycloneDX SBOM entry per NVIDIA component in `/usr/share/licenses/nvidia-cuda/`. A closure test (`inference-node-image-llm-closure-check`) refuses any NVIDIA header, static library or tool, `cuda_cccl` (its headers are under the EULA, not open source), and any CUDA library outside that list. The EULA's condition that the image not be a stand-alone SDK redistribution is accepted as a residual risk.

  **`voice` and `all`:** _approved 2026-11-29 by ZK (inference-node q9, Q24 (a))._ Every NVIDIA file in them comes from PyTorch's `nvidia-*` wheels, Triton, or a wheel that vendors one (ctranslate2's cuDNN, torchvision's `libcudart` and `libnvjpeg`). They are stripped to the runtime: the shared libraries Attachment A lists, cuDNN's and cuSPARSELt's `.so` files (their supplements make them distributable), and NCCL (BSD-3-Clause) and NVTX (Apache-2.0). The CUDA-EULA headers, every static library, Triton's NVIDIA tools (`ptxas`, `cuobjdump`, `nvdisasm`) and the libraries Attachment A does not list (`libcusolverMg`, CUPTI's `nvperf`, `checkpoint` and `pcsampling` libraries) are removed. Each wheel's licence text is in `/usr/share/licenses/nvidia/<wheel>/`, with a CycloneDX SBOM entry per NVIDIA wheel and per vendored library. A closure test (`voice-closure-check`) refuses anything outside that list and is proven against the unstripped CUDA runtime wheel. Accepted: `torch.compile` and Triton kernels cannot run, and the SDK licences' conditions (the distributable files "only accessed by your application", distribution terms "consistent with" NVIDIA's) are a residual risk, as for `llm`.

  **vLLM and SGLang images: the toolchain is fetched on first start** (_approved 2026-11-29 by ZK (inference-node q15, Q36 (b))_). Unlike the voice engines, vLLM and SGLang compile kernels on the GPU at first use, with NVIDIA's compiler and headers, which Attachment A does not list. A public image that carries either engine leaves out `nvidia-cuda-nvcc`, `nvidia-cuda-cccl`, Triton's NVIDIA tools (`ptxas`, `cuobjdump`, `nvdisasm`) and `nvidia-mathdx`; everything else follows the `voice` rule above. On first start, the user's node fetches those wheels from PyPI, NVIDIA's own distribution, only after the user accepts NVIDIA's licence with an explicit flag or environment variable that the image's one-liner documents. The wheels are pinned by hash like every other input and kept in the node's volume, so later starts need no network. Without the acceptance, the node refuses to start those engines and names the flag. A closure test proves the image holds none of the fetched files. On our own hosts, the NixOS module runs the engines with the toolchain from our binary cache: running NVIDIA's wheels on our machines is not redistribution.

**One-liners.** Each documented use is one line:

```sh
docker run -d --name ah-inference --restart unless-stopped --gpus all --cpu-shares 8192 --tmpfs /tmp:exec,size=2g -p 8769:8769 -p 8080:8080 -v ah-inference:/var/lib/ah-inference -v /etc/ah/inference-node-key:/run/secrets/inference-node-key:ro ghcr.io/agent-harbor/inference-node:<ver>-llm
docker run -d --name ah-inference --restart unless-stopped --gpus all --cpu-shares 8192 --tmpfs /tmp:exec,size=2g -p 8769-8772:8769-8772 -v ah-inference:/var/lib/ah-inference -v /etc/ah/inference-node-key:/run/secrets/inference-node-key:ro ghcr.io/agent-harbor/inference-node:<ver>-voice
```

On hosts that use the NVIDIA Container Device Interface, `--device nvidia.com/gpu=all` replaces `--gpus all`. Model files are never in the image: they go into the volume on first start (IN-AREQ3).

**NixOS module.** `nix/nixos-modules/ah-inference-node.nix` runs one systemd unit per engine plus the control unit, with the GPU plan, CPU weights and key from its options.

## AgentHarborOS

Privacy-preserving inference is part of the AgentHarborOS vision (operator, 2026-11-27). Its spec text and milestones live in the platform repository (`specs/AgentHarborOS-Privacy-Preserving-Inference.md`, proposed, and milestone M8 of `specs/AgentHarborOS.milestones.org`).

This node is the workload that AgentHarborOS's inference profile is built from:

- the same engines;
- the same catalog;
- the same pinned model digests.

The node itself makes no confidentiality claim. Pinning (IN-AREQ2) and revision reporting (IN-AREQ6) are what an attested build later binds into its evidence.

## Code layout

| What                                                                                           | Where                          |
| ---------------------------------------------------------------------------------------------- | ------------------------------ |
| `crates/ah-inference-node`: control API, supervisor, model manager, GPU plan, auth, enrollment | agent-harbor                   |
| `services/voice-talker/`, moved from `PoC/voice-mode/talker` with its history (see below)      | agent-harbor                   |
| The model catalog                                                                              | agent-harbor                   |
| `openai-audio-http` and `realtime-ws` backends                                                 | agent-harbor `crates/ah-voice` |
| NixOS module and image derivations                                                             | agent-harbor `nix/`            |
| Host choices: profile, GPUs, models, keys                                                      | infra `machines/server/`       |
| Experiments and benchmarks                                                                     | agent-harbor `PoC/voice-mode`  |

**The talker's move.** Only the service moves: `server.py`, `minicpm.py`, `onset.py`, `gpu/`, its tests and its README. `talker/spike/` and `talker/integ/` stay in `PoC/voice-mode`. `latency/` reaches the talker through one `TALKER_DIR` constant. Until the move, the node runs the talker from `PoC/` (the `voice-talker` program).
