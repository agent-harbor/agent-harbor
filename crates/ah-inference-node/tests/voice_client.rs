// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IN2's verification against the node itself: ah-voice's `openai-audio-http`
//! backend, configured with the node's control URL alone, reads the node's
//! real `/v1/node` manifest and reaches its speech-to-text engine on the port
//! the manifest gives (Inference-Node.md IN-AREQ4, IN-AREQ5, IN-AREQ9).
//!
//! **Why a fixture engine.** Speaches needs its model and Python stack; what
//! is under test is the client and the node working together: the node's
//! supervisor starting the engine with the node key, its control API and
//! manifest behind that key, and the client following the manifest to the
//! engine with the key. So the engine is a small Python server that takes
//! `--port` as Speaches does, answers `/health`, checks the bearer key
//! against the `API_KEY` the node gives it (as Speaches does), and answers
//! transcription requests. Everything else is the production code: the
//! node's supervisor, control API and manifest, and ah-voice's backend.

use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_inference_node::catalog::CATALOG_SCHEMA;
use ah_inference_node::config::ConfigFile;
use ah_inference_node::gpu::GpuTool;
use ah_inference_node::models::ModelManager;
use ah_inference_node::server::{AppState, router};
use ah_inference_node::supervisor::Supervisor;
use ah_voice::backend::{AsrBackend, AsrOptions, AudioInput};
use ah_voice::config::VoiceBackendDefinition;
use ah_voice::http_backends::OpenAiAudioAsrBackend;
use sha2::{Digest, Sha256};

const KEY: &str = "s3cret";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

/// A Speaches stand-in: `/health`, and `/v1/audio/transcriptions` behind the
/// `API_KEY` the node sets. It records each transcription request's path.
fn fixture_speaches(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("fake-speaches");
    write_exec(
        &path,
        &format!(
            r#"#!/usr/bin/env python3
import http.server, json, os, sys
args = sys.argv[1:]
port = int(args[args.index("--port") + 1])
key = os.environ.get("API_KEY")
seen = "{seen}"
class H(http.server.BaseHTTPRequestHandler):
    def authorized(self):
        return key is None or self.headers.get("Authorization") == "Bearer " + key
    def do_GET(self):
        if self.path == "/health":
            self.send_response(200); self.end_headers(); self.wfile.write(b"ok")
        else:
            self.send_response(404); self.end_headers()
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        self.rfile.read(length)
        if not self.authorized():
            self.send_response(401); self.end_headers(); return
        if self.path != "/v1/audio/transcriptions":
            self.send_response(404); self.end_headers(); return
        with open(seen, "a") as f:
            f.write(self.path + "\n")
        body = json.dumps({{"text": " heard through the node "}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
"#,
            seen = dir.join("seen.txt").display()
        ),
    );
    path
}

fn wav() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::new(&mut out, spec).unwrap();
    for i in 0..1600 {
        w.write_sample((i % 64) as i16 * 100).unwrap();
    }
    w.finalize().unwrap();
    out.into_inner()
}

#[tokio::test]
async fn ah_voice_reaches_the_nodes_stt_engine_through_the_control_url() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // A one-file stt model, already in place. Speaches loads by Hugging Face
    // repository id, so the file's URL has that form (nothing is fetched:
    // pull-on-start is off).
    let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let sha = hex::encode(Sha256::digest(&data));
    std::fs::write(
        dir.join("catalog.toml"),
        format!(
            "schema = \"{CATALOG_SCHEMA}\"\n[[model]]\nid = \"tiny-stt\"\ndescription = \"t\"\nengine = \"speaches\"\ncapabilities = [\"stt\"]\nlicense = \"MIT\"\nrevision = \"0123456789abcdef0123456789abcdef01234567\"\n[[model.file]]\npath = \"model.bin\"\nurl = \"https://huggingface.co/fixture/tiny-stt/resolve/0123456789abcdef0123456789abcdef01234567/model.bin\"\nsize = {}\nsha256 = \"{sha}\"\n",
            data.len()
        ),
    )
    .unwrap();
    std::fs::write(dir.join("key"), format!("{KEY}\n")).unwrap();
    let engine_port = free_port();
    std::fs::write(
        dir.join("node.toml"),
        format!(
            "[inference-node]\nlisten = \"127.0.0.1\"\nport = {}\napi-key-file = \"{}\"\nmodels-dir = \"{}\"\ncatalog = \"catalog.toml\"\npull-on-start = false\nprograms = {{ speaches = \"{}\" }}\n[[inference-node.engine]]\ncapability = \"stt\"\nengine = \"speaches\"\nmodel = \"tiny-stt\"\nport = {engine_port}\n",
            free_port(),
            dir.join("key").display(),
            dir.join("models").display(),
            fixture_speaches(dir).display(),
        ),
    )
    .unwrap();
    let (file, catalog) = ConfigFile::load(&dir.join("node.toml")).unwrap();
    let manager = ModelManager::new(&file.node.models_dir, None).unwrap();
    let model_file = file.node.models_dir.join("tiny-stt/model.bin");
    std::fs::create_dir_all(model_file.parent().unwrap()).unwrap();
    std::fs::write(&model_file, &data).unwrap();
    manager.verify(catalog.get("tiny-stt").unwrap()).unwrap();
    let node = Arc::new(file.node);
    let catalog = Arc::new(catalog);

    let sup = Arc::new(Supervisor::new(
        node.clone(),
        catalog.clone(),
        manager.clone(),
        GpuTool::default(),
    ));
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(sup.clone().run(rx));
    let state = AppState {
        node: node.clone(),
        catalog: catalog.clone(),
        manager,
        gpu_tool: GpuTool::default(),
        statuses: sup.statuses(),
        key: Some(Arc::new(KEY.to_string())),
        http: reqwest::Client::new(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });

    // Wait until the node reports the engine in its manifest as ready.
    let http = reqwest::Client::new();
    let mut ready = false;
    for _ in 0..150 {
        if let Ok(r) = http.get(format!("{control}/v1/node")).bearer_auth(KEY).send().await {
            if let Ok(m) = r.json::<serde_json::Value>().await {
                if m["capabilities"].as_array().is_some_and(|c| {
                    c.iter().any(|c| c["capability"] == "stt" && c["state"] == "ready")
                }) {
                    ready = true;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !ready {
        let health = http
            .get(format!("{control}/health"))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let manifest = http
            .get(format!("{control}/v1/node"))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        panic!(
            "the node never reported its stt engine ready\nhealth: {health}\nmanifest: {manifest}"
        );
    }

    // The client knows only the control URL and the key.
    // SAFETY: no other test in this binary reads this variable.
    unsafe { std::env::set_var("AH_INFERENCE_NODE_TEST_KEY", KEY) };
    let def = VoiceBackendDefinition {
        id: "node-stt".into(),
        kind: Some("openai-audio-http".into()),
        url: Some(control.clone()),
        api_key_env: Some("AH_INFERENCE_NODE_TEST_KEY".into()),
        ..Default::default()
    };
    let asr = OpenAiAudioAsrBackend::from_backend_definition(&def).unwrap();
    let transcript = asr.transcribe(AudioInput::wav(wav()), AsrOptions::default()).await.unwrap();
    assert_eq!(transcript.text, "heard through the node");
    let seen = std::fs::read_to_string(dir.join("seen.txt")).unwrap();
    assert_eq!(
        seen.lines().collect::<Vec<_>>(),
        vec!["/v1/audio/transcriptions"],
        "the engine answered"
    );

    tx.send(true).unwrap();
}
