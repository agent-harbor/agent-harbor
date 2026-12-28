// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Voice endpoint pairing end to end (milestone VA-I1; `specs/Voice-Apps.md`
//! § "Pairing and signed requests"; `specs/REST-Service/API.md` "Voice
//! endpoints").
//!
//! `voice_endpoint_pairing_integration`: a real hub (`ah server start`, a
//! single-user process with API-key authentication and file-backed SQLite)
//! and a real endpoint process (`ah voice endpoint pair`). The endpoint makes
//! its key, asks to pair and prints its code; the test, as the user on a
//! trusted device, lists the waiting pairing, types a wrong code (refused),
//! then the right one with a room. The endpoint learns it is paired, and the
//! hub's `voice-endpoints.toml` holds its entry. Then:
//!
//! - `ah voice endpoint status` says so, and names the hub's reason when it is
//!   refused for another than being unpaired;
//! - `ah voice endpoint pair` with the paired key ends at once with the same
//!   endpoint id, and asks for no code;
//! - an unpaired key, asking about the pairing, is refused (negative control:
//!   the same request signed with the pinned key is answered), and so is a
//!   replay;
//! - unpairing revokes at once: the next status request is refused, the
//!   registry is empty, and the config entry stays.
//!
//! # Mocks
//!
//! None: both sides are the shipped `ah` binary, over real HTTP on loopback.
//! The "trusted device" is the test's own HTTP client with the hub's API key,
//! which is how any user client reaches these routes.

#![cfg(unix)]

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;
use ah_vault_crypto::sign::ProvenanceSigner;
use ah_voice_endpoint::wire::PAIRINGS_PATH;
use anyhow::{Context as _, Result, ensure};
use oss_hub_harness::{ChildGuard, Hub, TestLog, ah_bin};
use reqwest::StatusCode;
use serde_json::{Value, json};

const SUITE: &str = "voice_endpoint_pairing";

fn user(hub: &Hub, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    request.header(
        reqwest::header::AUTHORIZATION,
        format!("ApiKey {}", hub.api_key),
    )
}

/// `ah voice endpoint status` against `dir`: (success, stdout + stderr).
fn endpoint_status(dir: &Path, log: &mut TestLog) -> Result<(bool, String)> {
    let out = Command::new(ah_bin())
        .args(["voice", "endpoint", "status", "--state-dir"])
        .arg(dir)
        .reliable_output()
        .context("run ah voice endpoint status")?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    log.record(format!("status -> {} {text}", out.status));
    Ok((out.status.success(), text))
}

/// A GET of `path` signed by `signer` as `as_endpoint`.
async fn signed_get(
    hub: &Hub,
    path: &str,
    signer: &ProvenanceSigner,
    as_endpoint: &str,
) -> Result<StatusCode> {
    let headers =
        ah_voice_endpoint::request::sign(signer, as_endpoint, "GET", path, b"", chrono::Utc::now());
    let mut request = reqwest::Client::new().get(format!("{}{path}", hub.rest_base()));
    for (name, value) in headers.pairs() {
        request = request.header(name, value);
    }
    Ok(request.send().await?.status())
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_endpoint_pairing_integration() -> Result<()> {
    let mut log = TestLog::create(SUITE, "voice_endpoint_pairing_integration")?;
    let tmp = tempfile::tempdir()?;
    let hub = Hub::new(tmp.path().join("hub-home"), "va-i1")?;
    let _server = hub.start(&[], &mut log, "hub start").await?;
    let http = reqwest::Client::new();
    let endpoint_dir = tmp.path().join("endpoint");

    // The endpoint starts pairing and prints its code.
    let mut pair = Command::new(ah_bin())
        .args([
            "voice",
            "endpoint",
            "pair",
            "--hub",
            &hub.rest_base(),
            "--name",
            "kitchen-board",
            "--poll-secs",
            "1",
        ])
        .arg("--state-dir")
        .arg(&endpoint_dir)
        .stdout(Stdio::piped())
        .stderr(log.stdio()?)
        .spawn()
        .context("spawn ah voice endpoint pair")?;
    let stdout = pair.stdout.take().context("pair stdout")?;
    let mut pair = ChildGuard(Some(pair));
    let mut lines = BufReader::new(stdout).lines();
    let code = loop {
        let line = lines.next().context("pair exited before printing a code")??;
        log.record(format!("pair: {line}"));
        if let Some(code) = line.strip_prefix("Pairing code: ") {
            break code.trim().to_string();
        }
    };
    ensure!(
        code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()),
        "a 6-digit code; {}",
        log.context()
    );
    ensure!(
        std::fs::metadata(endpoint_dir.join("endpoint-key"))?.permissions().mode_bits() == 0o600,
        "the key file is private; {}",
        log.context()
    );

    // The trusted device lists the waiting pairing; the code is not in it.
    let listed: Value = user(
        &hub,
        http.get(format!("{}{PAIRINGS_PATH}", hub.rest_base())),
    )
    .send()
    .await?
    .json()
    .await?;
    log.record(format!("waiting: {listed}"));
    let pairings = listed["pairings"].as_array().context("pairings")?;
    ensure!(
        pairings.len() == 1,
        "one waiting pairing; {}",
        log.context()
    );
    ensure!(
        pairings[0]["deviceName"] == "kitchen-board",
        "its name; {}",
        log.context()
    );
    ensure!(
        !listed.to_string().contains(&code),
        "the code is never listed; {}",
        log.context()
    );
    let pairing_id = pairings[0]["pairingId"].as_str().context("pairingId")?.to_string();
    // Without the user's credential, the listing is refused.
    let anonymous = http.get(format!("{}{PAIRINGS_PATH}", hub.rest_base())).send().await?.status();
    ensure!(
        anonymous == StatusCode::UNAUTHORIZED,
        "listing needs the user ({anonymous}); {}",
        log.context()
    );

    // A wrong code is refused and does not pair (negative control).
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let confirm = format!("{}{PAIRINGS_PATH}/{pairing_id}/confirm", hub.rest_base());
    let r = user(&hub, http.post(&confirm))
        .json(&json!({ "code": wrong, "room": "kitchen" }))
        .send()
        .await?;
    ensure!(
        r.status() == StatusCode::UNPROCESSABLE_ENTITY,
        "a wrong code is 422 ({}); {}",
        r.status(),
        log.context()
    );
    let body: Value = r.json().await?;
    ensure!(
        body["cancelled"] == false,
        "one wrong code does not cancel; {}",
        log.context()
    );

    // The right code pairs it in the chosen room.
    let r = user(&hub, http.post(&confirm))
        .json(&json!({ "code": code, "room": "kitchen" }))
        .send()
        .await?;
    ensure!(
        r.status() == StatusCode::CREATED,
        "the right code pairs ({}); {}",
        r.status(),
        log.context()
    );
    let paired: Value = r.json().await?;
    log.record(format!("paired: {paired}"));
    let endpoint_id = paired["endpoint"]["endpointId"].as_str().context("endpointId")?.to_string();
    ensure!(
        paired["endpoint"]["room"] == "kitchen",
        "its room; {}",
        log.context()
    );
    ensure!(
        paired["endpoint"]["surface"]["kind"] == "endpoint",
        "its surface; {}",
        log.context()
    );

    // The endpoint learns it and exits.
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = pair.0.as_mut().context("pair child")?.try_wait()? {
            break status;
        }
        ensure!(
            Instant::now() < deadline,
            "the endpoint never learned it was paired; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let rest: Vec<String> = lines.map_while(Result::ok).collect();
    log.record(format!("pair exit {status}: {rest:?}"));
    ensure!(status.success(), "pair exits 0; {}", log.context());
    ensure!(
        rest.iter().any(|l| l == &format!("Paired as {endpoint_id}.")),
        "pair names its endpoint; {}",
        log.context()
    );
    pair.0 = None;

    // The hub wrote its entry in voice-endpoints.toml.
    let config_path = hub.ah_home.join("voice-endpoints.toml");
    let config: toml::Value = toml::from_str(&std::fs::read_to_string(&config_path)?)?;
    ensure!(
        config["endpoints"]["kitchen-board"]["room"].as_str() == Some("kitchen"),
        "the entry; {}",
        log.context()
    );

    // A paired endpoint's signed request is answered.
    let (ok, text) = endpoint_status(&endpoint_dir, &mut log)?;
    ensure!(
        ok && text.contains("\"paired\"") && text.contains(&endpoint_id),
        "status while paired; {}",
        log.context()
    );

    // The same id with another key is refused, and that is not "not paired".
    let copy = tmp.path().join("another-key");
    std::fs::create_dir(&copy)?;
    std::fs::copy(
        endpoint_dir.join("endpoint.json"),
        copy.join("endpoint.json"),
    )?;
    let (ok, text) = endpoint_status(&copy, &mut log)?;
    ensure!(
        !ok && text.contains("bad_signature") && !text.contains("not paired"),
        "status with another key; {}",
        log.context()
    );

    // Pairing again with the paired key ends at once, without a code.
    let again = Command::new(ah_bin())
        .args(["voice", "endpoint", "pair", "--name", "kitchen-board"])
        .args(["--hub", &hub.rest_base(), "--state-dir"])
        .arg(&endpoint_dir)
        .reliable_output()
        .context("run ah voice endpoint pair again")?;
    let text = String::from_utf8_lossy(&again.stdout).into_owned();
    log.record(format!("pair again -> {} {text}", again.status));
    ensure!(
        again.status.success() && text.trim() == format!("Paired as {endpoint_id}."),
        "a paired key learns its id; {}",
        log.context()
    );

    // An unpaired key asking about the pairing is refused; the pinned
    // key's own request is answered (negative control), and its replay is not.
    let path = format!("{PAIRINGS_PATH}/{pairing_id}");
    let stranger = ProvenanceSigner::generate();
    ensure!(
        signed_get(&hub, &path, &stranger, &pairing_id).await? == StatusCode::UNAUTHORIZED,
        "{}",
        log.context()
    );
    let pinned = ah_voice_endpoint::key::EndpointKey::load_or_create(&endpoint_dir)?;
    let headers = ah_voice_endpoint::request::sign(
        pinned.signer(),
        &pairing_id,
        "GET",
        &path,
        b"",
        chrono::Utc::now(),
    );
    let send = || {
        let mut request = http.get(format!("{}{path}", hub.rest_base()));
        for (name, value) in headers.pairs() {
            request = request.header(name, value);
        }
        request.send()
    };
    ensure!(
        send().await?.status() == StatusCode::OK,
        "the pinned key is answered; {}",
        log.context()
    );
    ensure!(
        send().await?.status() == StatusCode::UNAUTHORIZED,
        "a replay is refused; {}",
        log.context()
    );

    // The registry lists it.
    let registry: Value = user(
        &hub,
        http.get(format!("{}/api/v1/voice/endpoints", hub.rest_base())),
    )
    .send()
    .await?
    .json()
    .await?;
    ensure!(
        registry["endpoints"].as_array().map(Vec::len) == Some(1),
        "the registry; {}",
        log.context()
    );

    // Unpairing revokes at once.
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
    let (ok, text) = endpoint_status(&endpoint_dir, &mut log)?;
    ensure!(
        !ok && text.contains("not paired"),
        "refused once unpaired; {}",
        log.context()
    );
    ensure!(
        signed_get(&hub, &path, pinned.signer(), &pairing_id).await? == StatusCode::UNAUTHORIZED,
        "{}",
        log.context()
    );
    let registry: Value = user(
        &hub,
        http.get(format!("{}/api/v1/voice/endpoints", hub.rest_base())),
    )
    .send()
    .await?
    .json()
    .await?;
    ensure!(
        registry["endpoints"].as_array().map(Vec::len) == Some(0),
        "the registry is empty; {}",
        log.context()
    );
    ensure!(
        std::fs::read_to_string(&config_path)?.contains("kitchen-board"),
        "the entry stays; {}",
        log.context()
    );
    log.record("ok");
    Ok(())
}

/// `Permissions::mode() & 0o777`, as a method for readability above.
trait ModeBits {
    fn mode_bits(&self) -> u32;
}

impl ModeBits for std::fs::Permissions {
    fn mode_bits(&self) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        self.mode() & 0o777
    }
}
