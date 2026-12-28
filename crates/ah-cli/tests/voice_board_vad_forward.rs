// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The small-board endpoint against a real hub (milestone VA-I10;
//! `specs/Voice-Apps.md` § "Endpoints too slow for a spotter", § Health,
//! § Endpoint configuration; `specs/REST-Service/API.md` "Voice endpoints").
//!
//! `voice_board_vad_forward_against_a_real_hub`: a real hub (`ah server
//! start`, single-user, API key, file-backed SQLite). The board pairs through
//! its own pairing flow (`ah_voice_board::link::pair`); the test, as the user
//! on a trusted device, types the code. Then the board service runs on a WAV
//! fixture, over real signed HTTP on loopback:
//!
//! - with the entry the hub wrote at pairing (no `listening` key, so the
//!   spotter), the board sends no audio, and its beat says why;
//! - once the user's entry says `listening = "vad-forward"`, the next beat's
//!   `configVersion` makes the board read its entry, and the fixture's two
//!   segments reach the hub's ring: the registry shows 2 segments and their
//!   length, never their audio;
//! - negative controls: another key signing as the board, a chunk out of
//!   order, a chunk over 5 s, a beat with an unknown field and a heartbeat
//!   for another endpoint are refused; the same requests signed properly
//!   are answered;
//! - unpairing empties the ring and refuses the board's next chunk.
//!
//! # Mocks
//!
//! None: the hub is the shipped `ah` binary; the board is the shipped
//! service, in-process, with a WAV fixture in place of its microphone (no
//! microphone is opened, nothing plays).

#![cfg(unix)]

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use ah_vault_crypto::sign::ProvenanceSigner;
use ah_voice_board::capture::{FRAME_SAMPLES, FileCapture, write_fixture};
use ah_voice_board::device::DeviceProbe;
use ah_voice_board::duplex::HalfDuplex;
use ah_voice_board::link::{HttpHub, HubUrl, pair};
use ah_voice_board::service::{NEEDS_VAD_FORWARD, Service};
use ah_voice_board::vad::EnergyVad;
use ah_voice_endpoint::key::EndpointKey;
use ah_voice_endpoint::segment::{ChunkPlace, MAX_CHUNK_SAMPLES, encode_pcm};
use ah_voice_endpoint::wire::PAIRINGS_PATH;
use anyhow::{Context as _, Result, ensure};
use oss_hub_harness::{Hub, TestLog};
use reqwest::StatusCode;
use serde_json::{Value, json};

const SUITE: &str = "voice_board_vad_forward";
const BOARD: &str = "test-board";

fn tone(secs: f64) -> Vec<i16> {
    (0..(secs * 16_000.0) as usize)
        .map(|i| (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 16_000.0).sin()) as i16)
        .collect()
}

fn silence(secs: f64) -> Vec<i16> {
    vec![0; (secs * 16_000.0) as usize]
}

fn user(hub: &Hub, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request.header(
        reqwest::header::AUTHORIZATION,
        format!("ApiKey {}", hub.api_key),
    )
}

async fn registry_entry(hub: &Hub, endpoint_id: &str) -> Result<Value> {
    let registry: Value = user(
        hub,
        reqwest::Client::new().get(format!("{}/api/v1/voice/endpoints", hub.rest_base())),
    )
    .send()
    .await?
    .json()
    .await?;
    registry["endpoints"]
        .as_array()
        .and_then(|a| a.iter().find(|e| e["endpointId"] == endpoint_id).cloned())
        .context("the endpoint in the registry")
}

/// A request signed by `signer` as `as_endpoint`.
async fn signed(
    hub: &Hub,
    method: &str,
    path_and_query: &str,
    content_type: &str,
    body: Vec<u8>,
    signer: &ProvenanceSigner,
    as_endpoint: &str,
) -> Result<StatusCode> {
    let headers = ah_voice_endpoint::request::sign(
        signer,
        as_endpoint,
        method,
        path_and_query,
        &body,
        chrono::Utc::now(),
    );
    let url = format!("{}{path_and_query}", hub.rest_base());
    let mut request = match method {
        "GET" => reqwest::Client::new().get(url),
        _ => reqwest::Client::new().post(url).header("content-type", content_type).body(body),
    };
    for (name, value) in headers.pairs() {
        request = request.header(name, value);
    }
    Ok(request.send().await?.status())
}

/// Run the board service over `fixture` and beat once (blocking: it uses
/// the board's own blocking HTTP).
fn run_board(dir: std::path::PathBuf, fixture: std::path::PathBuf) -> Result<Service<HttpHub>> {
    let hub = HttpHub::from_state_dir(&dir)?;
    let allows = hub.url().allows_vad_forward();
    let mut service = Service::new(
        hub,
        Box::<EnergyVad>::default(),
        HalfDuplex::default(),
        DeviceProbe::none(),
        allows,
    );
    // First read, then a beat, which re-reads a changed entry.
    let _ = service.refresh_config();
    service.beat().map_err(|e| anyhow::anyhow!("beat: {e}"))?;
    use ah_voice_board::capture::Capture as _;
    let mut capture = FileCapture::open(&fixture, false)?;
    let mut frame = [0i16; FRAME_SAMPLES];
    while capture.read_frame(&mut frame)? {
        service.step(&frame);
    }
    service.finish();
    service.beat().map_err(|e| anyhow::anyhow!("beat: {e}"))?;
    Ok(service)
}

/// The hub's own empty home, AH_HOME and XDG dirs inside `root`. Refuses
/// when a daemon socket is already in its home: the hub must never meet a
/// daemon that is not its own.
fn scratch_env(ah_home: &Path, root: &Path) -> Result<Vec<(&'static str, OsString)>> {
    for sock in ["daemon.sock", "acp.sock"] {
        ensure!(
            !ah_home.join(sock).exists(),
            "{sock} already exists in the hub's home"
        );
    }
    let mut env = Vec::new();
    for (key, dir) in [
        ("XDG_CONFIG_HOME", "xdg-config"),
        ("XDG_STATE_HOME", "xdg-state"),
        ("XDG_DATA_HOME", "xdg-data"),
        ("XDG_CACHE_HOME", "xdg-cache"),
        ("XDG_RUNTIME_DIR", "xdg-run"),
    ] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path)?;
        // The runtime dir is the user's own (XDG base directory spec).
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        env.push((key, path.into_os_string()));
    }
    Ok(env)
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_board_vad_forward_against_a_real_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "voice_board_vad_forward_against_a_real_hub")?;
    let tmp = tempfile::tempdir()?;
    let hub = Hub::new(tmp.path().join("hub-home"), "va-i10")?;
    let env = scratch_env(&hub.ah_home, tmp.path())?;
    let _server = hub.start_with_env(&[], &[], &env, &mut log, "hub start").await?;
    let http = reqwest::Client::new();
    let board_dir = tmp.path().join("board");
    let fixture = tmp.path().join("bursts.wav");
    let parts = [
        silence(1.0),
        tone(2.0),
        silence(1.0),
        tone(0.5),
        silence(2.0),
    ];
    write_fixture(&fixture, &parts.concat())?;

    // The board pairs through its own flow; the user types its code.
    let url = HubUrl::parse(&hub.rest_base()).map_err(anyhow::Error::msg)?;
    ensure!(url.loopback && url.allows_vad_forward(), "a loopback hub");
    let (code_tx, code_rx) = std::sync::mpsc::channel::<String>();
    let pair_dir = board_dir.clone();
    let pairing = tokio::task::spawn_blocking(move || {
        pair(
            &url,
            BOARD,
            json!({"kind": "endpoint", "mic": true, "speaker": true, "screen": "none", "shared": true}),
            &pair_dir,
            Duration::from_millis(300),
            |code, _| {
                let _ = code_tx.send(code.to_string());
            },
        )
    });
    let code = tokio::task::spawn_blocking(move || code_rx.recv_timeout(Duration::from_secs(60)))
        .await?
        .context("the board printed no code")?;
    log.record(format!("code received ({} digits)", code.len()));
    let listed: Value = user(
        &hub,
        http.get(format!("{}{PAIRINGS_PATH}", hub.rest_base())),
    )
    .send()
    .await?
    .json()
    .await?;
    let pairing_id = listed["pairings"][0]["pairingId"].as_str().context("pairingId")?.to_string();
    let r = user(
        &hub,
        http.post(format!(
            "{}{PAIRINGS_PATH}/{pairing_id}/confirm",
            hub.rest_base()
        )),
    )
    .json(&json!({ "code": code, "room": "living room" }))
    .send()
    .await?;
    ensure!(
        r.status() == StatusCode::CREATED,
        "confirm ({}); {}",
        r.status(),
        log.context()
    );
    let endpoint_id = pairing.await?.context("pairing")?;
    log.record(format!("paired as {endpoint_id}"));

    // The entry the hub wrote has no `listening`: the board sends nothing.
    let service = {
        let (d, f) = (board_dir.clone(), fixture.clone());
        tokio::task::spawn_blocking(move || run_board(d, f)).await??
    };
    log.record(format!("spotter entry: {:?}", service.counters));
    ensure!(
        service.counters.chunks_sent == 0 && service.counters.chunks_dropped == 0,
        "no audio under the default entry; {}",
        log.context()
    );
    let entry = registry_entry(&hub, &endpoint_id).await?;
    log.record(format!("registry: {entry}"));
    ensure!(
        entry["heartbeat"]["listening"] == "off"
            && entry["heartbeat"]["cannotListen"] == NEEDS_VAD_FORWARD
            && entry["ring"]["segments"] == 0,
        "the beat says why; {}",
        log.context()
    );

    // The user's entry: vad-forward.
    let config_path = hub.ah_home.join("voice-endpoints.toml");
    let mut config: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    config["endpoints"][BOARD].as_table_mut().context("the board's entry")?.insert(
        "listening".into(),
        toml::Value::String("vad-forward".into()),
    );
    std::fs::write(&config_path, toml::to_string(&config)?)?;

    let service = {
        let (d, f) = (board_dir.clone(), fixture.clone());
        tokio::task::spawn_blocking(move || run_board(d, f)).await??
    };
    log.record(format!("vad-forward entry: {:?}", service.counters));
    ensure!(
        service.counters.chunks_sent == 2 && service.counters.chunks_dropped == 0,
        "both segments sent; {}",
        log.context()
    );
    let entry = registry_entry(&hub, &endpoint_id).await?;
    log.record(format!("registry: {entry}"));
    ensure!(
        entry["ring"]["segments"] == 2 && entry["ring"]["heldMs"] == 3500,
        "the ring holds the two segments (2.5 s + 1.0 s); {}",
        log.context()
    );
    ensure!(
        entry["heartbeat"]["listening"] == "on"
            && entry["heartbeat"].get("lastSpotterHit").is_none()
            && entry["heartbeat"]["receivedAt"].is_string(),
        "the latest beat; {}",
        log.context()
    );
    let text = entry.to_string();
    ensure!(
        !text.contains("samples") && !text.contains("audio"),
        "the registry shows no audio; {}",
        log.context()
    );

    // The board's own config read.
    let key = EndpointKey::load_or_create(&board_dir)?;
    let config_path_q = format!("/api/v1/voice/endpoints/{endpoint_id}/config");
    ensure!(
        signed(
            &hub,
            "GET",
            &config_path_q,
            "",
            Vec::new(),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::OK,
        "the config read; {}",
        log.context()
    );

    // Negative controls, each beside the same request done right.
    let segments = format!("/api/v1/voice/endpoints/{endpoint_id}/segments");
    // The hand-sent chunks are 20 ms each, so each one starts where the one
    // before it ends: the hub refuses a chunk that goes back.
    let t0 = chrono::Utc::now();
    let place = |segment: u64, chunk: u32, last: bool| ChunkPlace {
        segment,
        chunk,
        start: t0 + chrono::Duration::milliseconds(20 * i64::from(chunk)),
        last,
    };
    let stranger = ProvenanceSigner::generate();
    let one = format!("{segments}?{}", place(90, 0, false).query());
    ensure!(
        signed(
            &hub,
            "POST",
            &one,
            "application/octet-stream",
            encode_pcm(&[1; 320]),
            &stranger,
            &endpoint_id
        )
        .await?
            == StatusCode::UNAUTHORIZED,
        "another key is refused; {}",
        log.context()
    );
    ensure!(
        signed(
            &hub,
            "POST",
            &one,
            "application/octet-stream",
            encode_pcm(&[1; 320]),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::ACCEPTED,
        "the board's key is answered; {}",
        log.context()
    );
    let skipped = format!("{segments}?{}", place(90, 2, true).query());
    ensure!(
        signed(
            &hub,
            "POST",
            &skipped,
            "application/octet-stream",
            encode_pcm(&[1; 320]),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::CONFLICT,
        "a chunk out of order is refused; {}",
        log.context()
    );
    let next = format!("{segments}?{}", place(90, 1, true).query());
    ensure!(
        signed(
            &hub,
            "POST",
            &next,
            "application/octet-stream",
            vec![0; (MAX_CHUNK_SAMPLES + 1) * 2],
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::PAYLOAD_TOO_LARGE,
        "a chunk over 5 s is refused; {}",
        log.context()
    );
    ensure!(
        signed(
            &hub,
            "POST",
            &next,
            "application/octet-stream",
            encode_pcm(&[1; 320]),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::ACCEPTED,
        "the next chunk is answered; {}",
        log.context()
    );
    let beat_path = format!("/api/v1/voice/endpoints/{endpoint_id}/heartbeat");
    let bad_beat = serde_json::to_vec(
        &json!({"uptimeSecs": 1, "listening": "on", "frames": 0, "audio": "x"}),
    )?;
    ensure!(
        signed(
            &hub,
            "POST",
            &beat_path,
            "application/json",
            bad_beat,
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::UNPROCESSABLE_ENTITY,
        "a beat with an unknown field is refused; {}",
        log.context()
    );
    let good_beat = serde_json::to_vec(&json!({"uptimeSecs": 1, "listening": "on", "frames": 0}))?;
    let other = "/api/v1/voice/endpoints/ep-someoneelse/heartbeat";
    ensure!(
        signed(
            &hub,
            "POST",
            other,
            "application/json",
            good_beat.clone(),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::UNAUTHORIZED,
        "a beat for another endpoint is refused; {}",
        log.context()
    );
    ensure!(
        signed(
            &hub,
            "POST",
            &beat_path,
            "application/json",
            good_beat,
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::OK,
        "a well-formed beat is answered; {}",
        log.context()
    );

    // Unpairing empties the ring and refuses the next chunk.
    let r = user(
        &hub,
        http.delete(format!(
            "{}/api/v1/voice/endpoints/{endpoint_id}",
            hub.rest_base()
        )),
    )
    .send()
    .await?;
    ensure!(
        r.status() == StatusCode::NO_CONTENT,
        "unpair ({}); {}",
        r.status(),
        log.context()
    );
    let again = format!("{segments}?{}", place(91, 0, true).query());
    ensure!(
        signed(
            &hub,
            "POST",
            &again,
            "application/octet-stream",
            encode_pcm(&[1; 320]),
            key.signer(),
            &endpoint_id
        )
        .await?
            == StatusCode::UNAUTHORIZED,
        "refused once unpaired; {}",
        log.context()
    );
    Ok(())
}
