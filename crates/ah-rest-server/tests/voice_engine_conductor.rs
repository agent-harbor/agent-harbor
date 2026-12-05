// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The hub's bridge to the real call engine (VCP-M1b's
//! `vcp_m1b_engine_bridge_against_the_conductor`,
//! `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org`;
//! `specs/Voice-Channel.md`, "The call engine of the product's calls";
//! `specs/REST-Service/API.md` § Voice Input, TTS, and Calls).
//!
//! A call request published without a talker summary rings, and the engine
//! prepares it: `engineReady`, then `openingReady`. The answering surface's
//! media socket carries the opening as audio, the call's events arrive on its
//! stream, and hang-up ends the call as `user_requested`.
//!
//! # Mocks
//!
//! None on the hub's side, and none of the engine's code. The engine is the
//! voice prototypes' conductor (`PoC/voice-mode/conductor/call_server.py`),
//! run as its own process with its engine endpoint on
//! (`tests/support/conductor_engine.py`). Its default talker is the cascade,
//! whose speech-to-text, chat and TTS are call-demo's local HTTP stubs
//! (`tests/test_cascade.py`), because the real ones need a GPU node. The
//! bearer token is the test's own.
//!
//! # Running it
//!
//! It needs the conductor's Python environment (`PoC/voice-mode/conductor/
//! run.sh` creates it), so it is ignored by default:
//! `cargo nextest run -p ah-rest-server --test voice_engine_conductor
//! --run-ignored only`. `AH_VOICE_CONDUCTOR_PYTHON` names its Python; by
//! default `~/.cache/agent-harbor/voice-poc/conductor/venv/bin/python`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode, VoiceCallServerConfig};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::{SinkExt as _, StreamExt as _};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const TOKEN: &str = "conductor-bridge-test-token";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-voice-engine-conductor");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The conductor, running as the engine, for as long as this value lives.
struct Conductor {
    child: tokio::process::Child,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Conductor {
    async fn start(log: &Path) -> Self {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let conductor = repo.join("PoC/voice-mode/conductor");
        let python = std::env::var_os("AH_VOICE_CONDUCTOR_PYTHON").map_or_else(
            || {
                PathBuf::from(std::env::var_os("HOME").expect("HOME"))
                    .join(".cache/agent-harbor/voice-poc/conductor/venv/bin/python")
            },
            PathBuf::from,
        );
        assert!(
            python.exists(),
            "the conductor's Python is not at {} (run PoC/voice-mode/conductor/run.sh once, or set AH_VOICE_CONDUCTOR_PYTHON)",
            python.display()
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let credentials = dir.path().join("credentials");
        std::fs::create_dir(&credentials).expect("credentials dir");
        let token = credentials.join("call-engine-token");
        std::fs::write(&token, TOKEN).expect("token");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600))
                .expect("token mode");
        }
        let port_file = dir.path().join("port");
        let output = std::fs::File::create(log).expect("conductor log");
        let mut child = tokio::process::Command::new(&python)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/conductor_engine.py"))
            .arg(&conductor)
            .arg(&port_file)
            .arg(&credentials)
            // The test runs in agent-harbor's dev shell, whose PYTHONPATH holds
            // that shell's Python packages (another Python version): the
            // conductor's venv must not see them.
            .env_remove("PYTHONPATH")
            .env_remove("PYTHONHOME")
            .stdin(Stdio::piped())
            .stdout(output.try_clone().expect("log"))
            .stderr(output)
            .kill_on_drop(true)
            .spawn()
            .expect("the conductor starts");
        let port = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let Ok(Some(status)) = child.try_wait() {
                    panic!(
                        "the conductor exited ({status}) before it answered (log: {})",
                        log.display()
                    );
                }
                if let Ok(text) = std::fs::read_to_string(&port_file) {
                    if let Ok(port) = text.trim().parse::<u16>() {
                        return port;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the conductor did not answer (log: {})", log.display()));
        Self {
            child,
            port,
            _dir: dir,
        }
    }

    fn engine_url(&self) -> String {
        format!("ws://127.0.0.1:{}/engine", self.port)
    }
}

impl Drop for Conductor {
    fn drop(&mut self) {
        // Closing its stdin stops the launcher, which stops the call server;
        // kill_on_drop is the fallback.
        drop(self.child.stdin.take());
    }
}

#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// A Server-Sent Events stream, read frame by frame.
struct Frames {
    response: reqwest::Response,
    buffer: String,
}

impl Frames {
    async fn open(client: &reqwest::Client, url: String) -> Self {
        let response = client.get(url).send().await.expect("stream");
        assert_eq!(response.status(), StatusCode::OK, "the stream opens");
        Self {
            response,
            buffer: String::new(),
        }
    }

    async fn next(&mut self, limit: Duration) -> Frame {
        tokio::time::timeout(limit, async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let block = self.buffer[..end].to_string();
                    self.buffer.drain(..end + 2);
                    let mut event = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(value) = line.strip_prefix("event:") {
                            event = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim());
                        }
                    }
                    if event.is_empty() {
                        continue;
                    }
                    return Frame {
                        event,
                        data: serde_json::from_str(&data).expect("a JSON frame"),
                    };
                }
                let chunk =
                    self.response.chunk().await.expect("bytes").expect("the stream stays open");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
        })
        .await
        .expect("a frame in time")
    }
}

#[tokio::test]
#[ignore = "needs the voice prototypes' conductor environment; run with --run-ignored only"]
async fn vcp_m1b_engine_bridge_against_the_conductor() {
    let mut log = TestLog::new("bridge");
    let conductor_log = log.path.with_extension("conductor.log");
    log.line(format!("conductor log: {}", conductor_log.display()));
    let conductor = Conductor::start(&conductor_log).await;

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        voice_call: VoiceCallServerConfig {
            engine_token: Some(TOKEN.into()),
            ..VoiceCallServerConfig::with_ring_timeout(Duration::from_secs(120))
                .with_engine_url(conductor.engine_url().as_str())
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1{path}", harness.rest_url);
    let mut rings = Frames::open(&client, url("/voice/rings/events")).await;

    // A call request without a talker summary: the engine briefs the talker
    // with the whole brief (API.md; call-surfaces q3, q4).
    let response = client
        .post(url("/manager/call-requests"))
        .json(&json!({
            "title": "The fes-m13 landing failed twice",
            "situation": "The same browser test failed on both landings.",
            "questions": ["Retry once more, or hold the branch?"],
            "brief": "# Call brief: The fes-m13 landing failed twice\n\nThe upload test failed on both landings.\n",
            "identifiers": ["fes-m13", "upload_dialog.spec.ts"],
        }))
        .send()
        .await
        .expect("publish");
    assert_eq!(response.status(), StatusCode::CREATED);
    let ring = response.json::<Value>().await.expect("json")["requestId"]
        .as_str()
        .expect("request id")
        .to_string();

    // Prepared on the real engine: ready, and its opening made while it rings.
    let (mut engine_ready, mut opening_ready) = (false, false);
    tokio::time::timeout(Duration::from_secs(60), async {
        while !(engine_ready && opening_ready) {
            let frame = rings.next(Duration::from_secs(60)).await;
            log.line(format!("ring {} {}", frame.event, frame.data));
            if frame.event == "ring_updated" && frame.data["ring"]["ringId"] == ring.as_str() {
                engine_ready = frame.data["ring"]["engineReady"] == true;
                opening_ready = frame.data["ring"]["openingReady"] == true;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the engine never readied the ring (log: {})",
            log.path.display()
        )
    });

    let response = client
        .post(url(&format!("/manager/call-requests/{ring}/accept")))
        .json(&json!({ "surface": { "id": "phone", "label": "Phone" } }))
        .send()
        .await
        .expect("accept");
    assert_eq!(response.status(), StatusCode::OK);
    let call = response.json::<Value>().await.expect("json")["callId"]
        .as_str()
        .expect("call id")
        .to_string();
    let mut events = Frames::open(&client, url(&format!("/voice/calls/{call}/events"))).await;
    let (mut media, _) = tokio_tungstenite::connect_async(
        url(&format!("/voice/calls/{call}/media?surface=phone")).replacen("http://", "ws://", 1),
    )
    .await
    .expect("the answering surface connects");

    // The prepared opening arrives as audio: 20 ms of 24 kHz PCM16 per message.
    let mut heard = 0;
    while heard < 5 {
        match tokio::time::timeout(Duration::from_secs(30), media.next())
            .await
            .expect("the opening's audio in time")
        {
            Some(Ok(Message::Binary(pcm))) => {
                assert_eq!(pcm.len(), 960, "a 20 ms frame of 24 kHz PCM16");
                heard += 1;
            }
            Some(Ok(_)) => {}
            other => panic!("the media socket ended: {other:?}"),
        }
    }
    // The microphone's frames go up (silence: no turn is taken).
    for _ in 0..25 {
        media.send(Message::Binary(vec![0; 640])).await.expect("mic audio");
    }

    // The opening is on the call's stream, as the talker said it.
    let opening = loop {
        let frame = events.next(Duration::from_secs(30)).await;
        log.line(format!("call {} {}", frame.event, frame.data));
        if frame.event == "transcript" && frame.data["role"] == "assistant" {
            break frame;
        }
    };
    assert!(
        !opening.data["text"].as_str().unwrap_or("").is_empty(),
        "the opening has words: {}",
        opening.data
    );

    // Hang up: the call ends as the user's request, and the stream ends.
    let response = client
        .post(url(&format!("/voice/calls/{call}/hangup")))
        .send()
        .await
        .expect("hangup");
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let ended = loop {
        let frame = events.next(Duration::from_secs(30)).await;
        log.line(format!("call {} {}", frame.event, frame.data));
        if frame.event == "ended" {
            break frame;
        }
    };
    assert_eq!(
        ended.data["reason"], "user_requested",
        "hang-up is the user's request (API.md: POST …/hangup, user_requested)"
    );
    drop(conductor);
}
