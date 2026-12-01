// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the supervisor and the control API
//! (Inference-Node.md IN-AREQ2, IN-AREQ4, IN-AREQ6, IN-AREQ7, IN-AREQ9).
//!
//! **Why a fixture engine.** Starting llama.cpp needs its binary and a model
//! load per test; what these tests check is the node's contract with *any*
//! engine: it is started with the configured command and environment, its
//! health is polled, a crash is restarted, a corrupted model never starts it,
//! and the control API reports all of that behind the key. So the engine is a
//! shell script that records its arguments and environment and serves
//! `GET /health` with Python's `http.server`. The exact llama.cpp and talker
//! command lines are unit-tested in `src/engines.rs`. The GPU tool is a
//! fixture script printing recorded `nvidia-smi` output, because no GPU is
//! assumed on a test host. Everything else is the production code against
//! real processes, sockets, files and locks.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_inference_node::catalog::{CATALOG_SCHEMA, Catalog};
use ah_inference_node::config::{ConfigFile, NodeConfig};
use ah_inference_node::gpu::GpuTool;
use ah_inference_node::models::ModelManager;
use ah_inference_node::server::{AppState, MANIFEST_SCHEMA, router};
use ah_inference_node::supervisor::{EngineState, Supervisor};
use sha2::{Digest, Sha256};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

/// The fixture engine: records its argv and CUDA_VISIBLE_DEVICES, then serves
/// a directory holding a `health` file on the `--port` it was given.
fn fixture_engine(dir: &Path) -> PathBuf {
    let path = dir.join("fake-llama-server");
    write_exec(
        &path,
        r#"#!/usr/bin/env bash
set -eu
here=$(dirname "$0")
port=""
prev=""
for a in "$@"; do
  if [ "$prev" = "--port" ]; then port="$a"; fi
  prev="$a"
done
printf '%s\n' "$*" > "$here/argv.txt"
printf '%s\n' "${CUDA_VISIBLE_DEVICES-unset}" > "$here/cuda.txt"
mkdir -p "$here/www"; echo ok > "$here/www/health"
echo $$ >> "$here/pids.txt"
exec python3 -m http.server "$port" --bind 127.0.0.1 --directory "$here/www"
"#,
    );
    path
}

/// A fixture `nvidia-smi`: prints the recorded file named by the query.
fn fixture_gpu_tool(dir: &Path, gpus: &str, apps: &str) -> GpuTool {
    std::fs::write(dir.join("gpus.csv"), gpus).unwrap();
    std::fs::write(dir.join("apps.csv"), apps).unwrap();
    let path = dir.join("nvidia-smi");
    write_exec(
        &path,
        &format!(
            "#!/usr/bin/env bash\ncase \"$*\" in *query-gpu*) cat {d}/gpus.csv;; *query-compute-apps*) cat {d}/apps.csv;; esac\n",
            d = dir.display()
        ),
    );
    GpuTool::new(path)
}

struct Node {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    node: Arc<NodeConfig>,
    catalog: Arc<Catalog>,
    manager: ModelManager,
    model_file: PathBuf,
}

/// A node with one llama-cpp engine on a one-file model whose bytes are
/// already in place and verified.
fn node(extra_engine_toml: &str, key: Option<&str>) -> Node {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let sha = hex::encode(Sha256::digest(&data));
    std::fs::write(
        dir.join("catalog.toml"),
        format!(
            "schema = \"{CATALOG_SCHEMA}\"\n[[model]]\nid = \"tiny\"\ndescription = \"t\"\nengine = \"llama-cpp\"\ncapabilities = [\"llm\"]\nlicense = \"MIT\"\nrevision = \"r\"\n[[model.file]]\npath = \"tiny.gguf\"\nurl = \"http://127.0.0.1:9/tiny.gguf\"\nsize = {}\nsha256 = \"{sha}\"\n",
            data.len()
        ),
    )
    .unwrap();
    let engine = fixture_engine(&dir);
    let key_line = match key {
        Some(k) => {
            std::fs::write(dir.join("key"), format!("{k}\n")).unwrap();
            format!("api-key-file = \"{}\"\n", dir.join("key").display())
        }
        None => String::new(),
    };
    std::fs::write(
        dir.join("node.toml"),
        format!(
            "[inference-node]\nlisten = \"127.0.0.1\"\nport = {}\n{key_line}models-dir = \"{}\"\ncatalog = \"catalog.toml\"\npull-on-start = false\nprograms = {{ llama-cpp = \"{}\" }}\n[[inference-node.engine]]\ncapability = \"llm\"\nengine = \"llama-cpp\"\nmodel = \"tiny\"\nalias = \"local-default\"\nport = {}\n{extra_engine_toml}",
            free_port(),
            dir.join("models").display(),
            engine.display(),
            free_port(),
        ),
    )
    .unwrap();
    let (file, catalog) = ConfigFile::load(&dir.join("node.toml")).unwrap();
    let manager = ModelManager::new(&file.node.models_dir, None).unwrap();
    let model_file = file.node.models_dir.join("tiny/tiny.gguf");
    std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
    std::fs::write(&model_file, &data).unwrap();
    manager.verify(catalog.get("tiny").unwrap()).unwrap();
    Node {
        _tmp: tmp,
        dir,
        node: Arc::new(file.node),
        catalog: Arc::new(catalog),
        manager,
        model_file,
    }
}

async fn wait_for_state(
    sup: &Supervisor,
    want: impl Fn(&EngineState) -> bool,
    what: &str,
) -> EngineState {
    let statuses = sup.statuses();
    for _ in 0..300 {
        if let Some(s) = statuses.read().await.get("llm") {
            if want(&s.state) {
                return s.state.clone();
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "the engine never reached {what}: {:?}",
        statuses.read().await.get("llm").map(|s| s.state.clone())
    );
}

#[tokio::test]
async fn the_supervisor_starts_an_engine_with_its_command_and_restarts_it_when_it_dies() {
    let n = node("", None);
    let sup = Arc::new(Supervisor::new(
        n.node.clone(),
        n.catalog.clone(),
        n.manager.clone(),
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));

    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready").await;
    let argv = std::fs::read_to_string(n.dir.join("argv.txt")).unwrap();
    assert!(
        argv.contains(&format!("--model {}", n.model_file.display())),
        "{argv}"
    );
    assert!(
        argv.contains("--alias local-default") && argv.contains("--n-gpu-layers 0"),
        "{argv}"
    );
    // A CPU engine sees no GPU.
    assert_eq!(
        std::fs::read_to_string(n.dir.join("cuda.txt")).unwrap().trim(),
        ""
    );
    let status = sup.statuses().read().await["llm"].clone();
    assert_eq!(status.settings_digest.len(), 12);
    assert_eq!(status.model_digest.len(), 64);

    // Kill the engine: the supervisor notices, and starts it again.
    let pid = status.pid.expect("a running engine has a pid");
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    wait_for_state(&sup, |s| matches!(s, EngineState::Failed { .. }), "failed").await;
    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready again").await;
    assert_eq!(sup.statuses().read().await["llm"].restarts, 1);

    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
    assert_eq!(
        sup.statuses().read().await["llm"].state,
        EngineState::Stopped
    );
}

/// A serving engine whose health check starts failing after the readiness
/// limit has passed is reported as starting, and keeps running: the limit
/// covers only the first start. In IN11's window of 2026-11-30, SGLang's
/// `/health` queued behind a long prefill, missed the 5 s client timeout
/// 31 minutes after the engine started, and the supervisor killed it as
/// "never ready" in the middle of the benchmark. The fixture stops
/// answering by removing its health file (`http.server` then answers 404).
#[tokio::test]
async fn a_ready_engine_whose_health_check_fails_later_is_reported_not_restarted() {
    let n = node("", None);
    let sup = Arc::new(
        Supervisor::new(
            n.node.clone(),
            n.catalog.clone(),
            n.manager.clone(),
            GpuTool::default(),
        )
        .with_ready_timeout(Duration::from_secs(2)),
    );
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));

    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready").await;
    let pid = sup.statuses().read().await["llm"].pid;
    // Well past the 2 s limit, the engine stops answering its health check.
    tokio::time::sleep(Duration::from_secs(3)).await;
    std::fs::remove_file(n.dir.join("www/health")).unwrap();
    wait_for_state(&sup, |s| *s == EngineState::Starting, "starting").await;
    // Several failed checks, each after the limit: still the same process.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let status = sup.statuses().read().await["llm"].clone();
    assert_eq!(status.state, EngineState::Starting, "{status:?}");
    assert_eq!(status.restarts, 0, "{status:?}");
    assert_eq!(status.pid, pid, "{status:?}");

    // It answers again: ready, without a restart.
    std::fs::write(n.dir.join("www/health"), "ok\n").unwrap();
    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready again").await;
    assert_eq!(sup.statuses().read().await["llm"].restarts, 0);

    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}

/// The other side of the limit: an engine that never answers its health
/// check is stopped once the readiness limit passes, and started again.
#[tokio::test]
async fn an_engine_that_never_becomes_ready_is_stopped_after_the_limit() {
    let n = node("", None);
    // The same fixture, minus its health file.
    let engine = std::fs::read_to_string(n.dir.join("fake-llama-server")).unwrap();
    let silent = engine.replace(
        r#"mkdir -p "$here/www"; echo ok > "$here/www/health""#,
        r#"mkdir -p "$here/www"; rm -f "$here/www/health""#,
    );
    assert_ne!(engine, silent, "the fixture's health line moved");
    write_exec(&n.dir.join("fake-llama-server"), &silent);
    let sup = Arc::new(
        Supervisor::new(
            n.node.clone(),
            n.catalog.clone(),
            n.manager.clone(),
            GpuTool::default(),
        )
        .with_ready_timeout(Duration::from_secs(2)),
    );
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));

    let state = wait_for_state(&sup, |s| matches!(s, EngineState::Failed { .. }), "failed").await;
    match state {
        EngineState::Failed { reason } => {
            assert!(reason.contains("no healthy answer"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    assert!(sup.statuses().read().await["llm"].restarts >= 1);

    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_corrupted_model_keeps_its_engine_from_starting() {
    // IN-AREQ2: a file whose digest does not match is never served.
    let n = node("", None);
    let mut bytes = std::fs::read(&n.model_file).unwrap();
    bytes[100] ^= 0xff;
    std::fs::write(&n.model_file, bytes).unwrap();
    let sup = Arc::new(Supervisor::new(
        n.node.clone(),
        n.catalog.clone(),
        n.manager.clone(),
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));
    let state = wait_for_state(
        &sup,
        |s| matches!(s, EngineState::Waiting { .. }),
        "waiting",
    )
    .await;
    let EngineState::Waiting { reason } = state else {
        unreachable!()
    };
    assert!(
        reason.contains("sha256") && reason.contains("tiny.gguf"),
        "{reason}"
    );
    assert!(
        !n.dir.join("argv.txt").exists(),
        "the engine must never have been started"
    );
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_foreign_holder_on_the_engines_gpu_keeps_it_waiting_and_is_named() {
    // IN-AREQ7, with a fixture nvidia-smi: GPU 1 is busy, the engine wants GPU 0
    // and GPU 0 holds 9000 MiB of someone else's memory.
    let n = node("gpus = [0]\ngpu-memory-budget-mib = 2048\n", None);
    let tool = fixture_gpu_tool(
        &n.dir,
        "0, GPU-a, RTX, 9000, 24576, 0\n",
        "GPU-a, 31337, voice-talker, 9000\n",
    );
    let sup = Arc::new(Supervisor::new(
        n.node.clone(),
        n.catalog.clone(),
        n.manager.clone(),
        tool,
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));
    let state = wait_for_state(
        &sup,
        |s| matches!(s, EngineState::Waiting { .. }),
        "waiting",
    )
    .await;
    let EngineState::Waiting { reason } = state else {
        unreachable!()
    };
    assert!(
        reason.contains("pid 31337 voice-talker (9000 MiB)"),
        "{reason}"
    );
    assert!(!n.dir.join("argv.txt").exists());
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}

async fn serve(
    n: &Node,
    key: Option<&str>,
) -> (String, Arc<Supervisor>, tokio::sync::watch::Sender<bool>) {
    let sup = Arc::new(Supervisor::new(
        n.node.clone(),
        n.catalog.clone(),
        n.manager.clone(),
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(sup.clone().run(rx));
    let state = AppState {
        node: n.node.clone(),
        catalog: n.catalog.clone(),
        manager: n.manager.clone(),
        gpu_tool: GpuTool::default(),
        statuses: sup.statuses(),
        key: key.map(|k| Arc::new(k.to_string())),
        http: reqwest::Client::new(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    (base, sup, tx)
}

#[tokio::test]
async fn every_route_requires_the_key_when_one_is_configured() {
    let n = node("", Some("s3cret"));
    let (base, _sup, tx) = serve(&n, Some("s3cret")).await;
    let http = reqwest::Client::new();
    for path in ["/health", "/v1/node", "/v1/node/load", "/v1/node/models"] {
        let none = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(none.status(), 401, "{path} without a key");
        assert_eq!(none.headers()["www-authenticate"], "Bearer");
        let wrong = http.get(format!("{base}{path}")).bearer_auth("s3creT").send().await.unwrap();
        assert_eq!(wrong.status(), 401, "{path} with a wrong key");
        let right = http.get(format!("{base}{path}")).bearer_auth("s3cret").send().await.unwrap();
        assert_ne!(right.status(), 401, "{path} with the key");
    }
    let prune = http.post(format!("{base}/v1/node/models/prune")).send().await.unwrap();
    assert_eq!(prune.status(), 401);
    tx.send(true).unwrap();
}

#[tokio::test]
async fn the_manifest_and_health_describe_what_is_served() {
    let n = node("args = { context-per-slot = 4096, slots = 2 }\n", None);
    let (base, sup, tx) = serve(&n, None).await;
    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready").await;
    let http = reqwest::Client::new();

    let health = http.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let health: serde_json::Value = health.json().await.unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["engines"][0]["state"], "ready");

    let manifest: serde_json::Value =
        http.get(format!("{base}/v1/node")).send().await.unwrap().json().await.unwrap();
    assert_eq!(manifest["schema"], MANIFEST_SCHEMA);
    let cap = &manifest["capabilities"][0];
    assert_eq!(cap["capability"], "llm");
    assert_eq!(cap["protocol"], "openai-chat");
    assert_eq!(cap["model"]["id"], "tiny");
    assert_eq!(cap["model"]["alias"], "local-default");
    assert_eq!(cap["model"]["digest"].as_str().unwrap().len(), 64);
    assert_eq!(cap["limits"]["context-per-slot"], 4096);

    let models: Vec<serde_json::Value> = http
        .get(format!("{base}/v1/node/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        models[0]["state"], "in-use",
        "the running engine holds its model"
    );

    // An engine that is down makes the node's health 503.
    tx.send(true).unwrap();
    wait_for_state(&sup, |s| *s == EngineState::Stopped, "stopped").await;
    let health = http.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), 503);
}

#[test]
fn the_settings_digest_follows_the_configuration() {
    let a = node("args = { slots = 2 }\n", None);
    let b = node("args = { slots = 3 }\n", None);
    let launch = |n: &Node| {
        // Ports are random per node, and the port is part of the command;
        // compare with a fixed one.
        let mut cfg = n.node.engines[0].clone();
        cfg.port = 1;
        let model = n.catalog.get("tiny").unwrap();
        let l = ah_inference_node::engines::launch(&cfg, model, Path::new("/m"), "127.0.0.1", None)
            .unwrap();
        ah_inference_node::supervisor::settings_digest(&cfg, &l)
    };
    let same = node("args = { slots = 2 }\n", None);
    assert_eq!(
        launch(&a),
        launch(&same),
        "equal settings give equal digests"
    );
    assert_ne!(launch(&a), launch(&b));
}

/// Regression (found in IN3's GPU smoke run, 2026-11-29): an engine the node
/// fronts (no key support of its own, a key, a listen address beyond
/// loopback) binds to its internal loopback port, and its public port belongs
/// to the key-checking front, which answers 401 without the key. The
/// supervisor probed the public port, so such an engine never became ready.
/// It must probe the engine's own port. The front is not started here, so a
/// probe of the public port finds nothing at all.
#[tokio::test]
async fn a_fronted_engine_becomes_ready_through_its_internal_port() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let data = b"a stand-in talker model\n".to_vec();
    let sha = hex::encode(Sha256::digest(&data));
    std::fs::write(
        dir.join("catalog.toml"),
        format!(
            "schema = \"{CATALOG_SCHEMA}\"\n[[model]]\nid = \"talker\"\ndescription = \"t\"\nengine = \"voice-talker\"\ncapabilities = [\"dialogue\"]\nlicense = \"MIT\"\nrevision = \"r\"\n[[model.file]]\npath = \"weights.bin\"\nurl = \"http://127.0.0.1:9/weights.bin\"\nsize = {}\nsha256 = \"{sha}\"\n",
            data.len()
        ),
    )
    .unwrap();
    std::fs::write(dir.join("key"), "s3cret\n").unwrap();
    // The engine binds to public + 10000 (front::INTERNAL_PORT_OFFSET), so
    // pick a free internal port and derive the public one from it.
    let internal = loop {
        let p = free_port();
        if p > ah_inference_node::front::INTERNAL_PORT_OFFSET {
            break p;
        }
    };
    let public = internal - ah_inference_node::front::INTERNAL_PORT_OFFSET;
    let engine = fixture_engine(&dir);
    std::fs::write(
        dir.join("node.toml"),
        format!(
            "[inference-node]\nlisten = \"0.0.0.0\"\nport = {}\napi-key-file = \"{}\"\nmodels-dir = \"{}\"\ncatalog = \"catalog.toml\"\npull-on-start = false\nprograms = {{ voice-talker = \"{}\" }}\n[[inference-node.engine]]\nname = \"llm\"\ncapability = \"dialogue\"\nengine = \"voice-talker\"\nmodel = \"talker\"\nport = {public}\n",
            free_port(),
            dir.join("key").display(),
            dir.join("models").display(),
            engine.display(),
        ),
    )
    .unwrap();
    let (file, catalog) = ConfigFile::load(&dir.join("node.toml")).unwrap();
    let manager = ModelManager::new(&file.node.models_dir, None).unwrap();
    let model = file.node.models_dir.join("talker/weights.bin");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, &data).unwrap();
    manager.verify(catalog.get("talker").unwrap()).unwrap();

    let sup = Arc::new(Supervisor::new(
        Arc::new(file.node),
        Arc::new(catalog),
        manager,
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));
    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready").await;
    // The engine was started on the internal port, bound to loopback.
    let argv = std::fs::read_to_string(dir.join("argv.txt")).unwrap();
    assert!(
        argv.contains(&format!("--port {internal}")) && argv.contains("--host 127.0.0.1"),
        "{argv}"
    );
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}

/// Regression (found in IN3's second GPU smoke run, 2026-11-29): Speaches
/// enforces the node's key on its own port (`API_KEY`), and the node's
/// warm-up `POST /api/ps/<repo>` carried no key, so Speaches answered 403
/// and never loaded its model. The warm-up must send the key to an engine
/// that enforces it. The fixture is a `speaches`-shaped engine: `/health`
/// answers anyone, the warm-up answers 201 only with
/// `Authorization: Bearer $API_KEY`, and it records which it saw.
#[tokio::test]
async fn the_warm_up_carries_the_key_to_an_engine_that_enforces_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let data = b"a stand-in whisper model\n".to_vec();
    let sha = hex::encode(Sha256::digest(&data));
    std::fs::write(
        dir.join("catalog.toml"),
        format!(
            "schema = \"{CATALOG_SCHEMA}\"\n[[model]]\nid = \"whisper\"\ndescription = \"t\"\nengine = \"speaches\"\ncapabilities = [\"stt\"]\nlicense = \"MIT\"\nrevision = \"0123456789abcdef0123456789abcdef01234567\"\n[[model.file]]\npath = \"model.bin\"\nurl = \"https://huggingface.co/org/whisper-ct2/resolve/0123456789abcdef0123456789abcdef01234567/model.bin\"\nsize = {}\nsha256 = \"{sha}\"\n",
            data.len()
        ),
    )
    .unwrap();
    std::fs::write(dir.join("key"), "s3cret\n").unwrap();
    let engine = dir.join("fake-speaches");
    write_exec(
        &engine,
        r#"#!/usr/bin/env bash
set -eu
here=$(dirname "$0")
port=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--port" ]; then port="$a"; fi
  prev="$a"
done
exec python3 - "$port" "$here/warmup.txt" <<'PY'
import http.server, os, sys
port, record = int(sys.argv[1]), sys.argv[2]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass
    def do_GET(self):
        self.send_response(200 if self.path == "/health" else 404)
        self.end_headers()
    def do_POST(self):
        ok = self.headers.get("Authorization") == "Bearer " + os.environ.get("API_KEY", "")
        with open(record, "a") as f:
            f.write(("authorized " if ok else "refused ") + self.path + "\n")
        self.send_response(201 if ok else 403)
        self.end_headers()
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
PY
"#,
    );
    std::fs::write(
        dir.join("node.toml"),
        format!(
            "[inference-node]\nlisten = \"127.0.0.1\"\nport = {}\napi-key-file = \"{}\"\nmodels-dir = \"{}\"\ncatalog = \"catalog.toml\"\npull-on-start = false\nprograms = {{ speaches = \"{}\" }}\n[[inference-node.engine]]\nname = \"llm\"\ncapability = \"stt\"\nengine = \"speaches\"\nmodel = \"whisper\"\nport = {}\n",
            free_port(),
            dir.join("key").display(),
            dir.join("models").display(),
            engine.display(),
            free_port(),
        ),
    )
    .unwrap();
    let (file, catalog) = ConfigFile::load(&dir.join("node.toml")).unwrap();
    let manager = ModelManager::new(&file.node.models_dir, None).unwrap();
    let model = file.node.models_dir.join("whisper/model.bin");
    std::fs::create_dir_all(model.parent().unwrap()).unwrap();
    std::fs::write(&model, &data).unwrap();
    manager.verify(catalog.get("whisper").unwrap()).unwrap();

    let sup = Arc::new(Supervisor::new(
        Arc::new(file.node),
        Arc::new(catalog),
        manager,
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(sup.clone().run(rx));
    wait_for_state(&sup, |s| *s == EngineState::Ready, "ready").await;
    // The warm-up runs just before the engine is marked ready.
    let record = std::fs::read_to_string(dir.join("warmup.txt")).unwrap_or_default();
    assert_eq!(
        record.trim(),
        "authorized /api/ps/org/whisper-ct2",
        "the warm-up must carry the key: {record}"
    );
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(60), task).await.unwrap().unwrap();
}
