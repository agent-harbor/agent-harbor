// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah voice endpoint`: the endpoint side of voice endpoint pairing
//! (`specs/Voice-Apps.md` § "Pairing and signed requests";
//! `specs/REST-Service/API.md` "Voice endpoints"; milestone VA-I1).
//!
//! - `pair` makes the endpoint's key on first start (step 1), asks the hub to
//!   pair (step 2), derives and prints the code for the user to type on a
//!   trusted device (step 3), and asks about the pairing, signed, until it is
//!   decided (step 5). On success it records the hub, the pairing and the
//!   endpoint id in its state directory.
//! - `status` asks the hub about the recorded pairing, signed: it prints the
//!   state, or says the endpoint is not paired when the hub refuses the key.
//!
//! The state directory holds `endpoint-key` (mode 0600) and `endpoint.json`;
//! it defaults to `voice-endpoint/` in the user's configuration directory.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_voice_endpoint::code::pairing_code;
use ah_voice_endpoint::key::EndpointKey;
use ah_voice_endpoint::wire::{
    PAIRINGS_PATH, PairingStarted, PairingState, PairingStatus, StartPairing,
};
use ah_voice_endpoint::{b64, b64_fixed, random_bytes};
use anyhow::{Context as _, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};

/// Write one line of the command's output. A failed write is returned as an
/// error, never a panic (`specs/Logging-Guidelines.md`): the pairing code is
/// the command's output, so a user who cannot see it must learn that it failed.
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout().lock(), $($arg)*)
    }};
}

/// The record of a pairing, in the state directory.
const STATE_FILE: &str = "endpoint.json";

#[derive(Subcommand)]
pub enum EndpointCommands {
    /// Pair this device with a hub: prints a code to type on a trusted device
    Pair {
        /// The hub's base URL, e.g. https://hub.home.arpa:8443
        #[arg(long)]
        hub: String,
        /// This device's name, shown on the trusted device
        #[arg(long)]
        name: String,
        /// The endpoint's surface as JSON (Voice-Channel.md § Surface
        /// capabilities); `kind` is "endpoint"
        #[arg(
            long,
            default_value = r#"{"kind":"endpoint","mic":true,"speaker":true,"screen":"none"}"#
        )]
        surface: String,
        /// Where the key and the pairing record are kept
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// How often to ask the hub whether the pairing is decided, in seconds
        #[arg(long, default_value = "2")]
        poll_secs: u64,
    },
    /// Ask the hub whether this endpoint is still paired
    Status {
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
    },
}

/// What `pair` records once the hub pairs the endpoint.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingRecord {
    hub: String,
    pairing_id: String,
    endpoint_id: Option<String>,
}

fn default_state_dir() -> anyhow::Result<PathBuf> {
    ah_core::ah_base_config_dir()
        .map(|d| d.join("voice-endpoint"))
        .context("no configuration directory; pass --state-dir")
}

pub async fn run(command: &EndpointCommands) -> anyhow::Result<()> {
    match command {
        EndpointCommands::Pair {
            hub,
            name,
            surface,
            state_dir,
            poll_secs,
        } => {
            let dir = match state_dir {
                Some(d) => d.clone(),
                None => default_state_dir()?,
            };
            let surface: serde_json::Value =
                serde_json::from_str(surface).context("--surface is not JSON")?;
            pair(
                hub,
                name,
                surface,
                &dir,
                Duration::from_secs((*poll_secs).max(1)),
            )
            .await
        }
        EndpointCommands::Status { state_dir } => {
            let dir = match state_dir {
                Some(d) => d.clone(),
                None => default_state_dir()?,
            };
            status(&dir).await
        }
    }
}

fn client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?)
}

/// A GET signed with the endpoint's key, as `signer`.
async fn signed_get(
    http: &reqwest::Client,
    hub: &str,
    path: &str,
    key: &EndpointKey,
    signer: &str,
) -> anyhow::Result<reqwest::Response> {
    let headers = ah_voice_endpoint::request::sign(
        key.signer(),
        signer,
        "GET",
        path,
        b"",
        chrono::Utc::now(),
    );
    let mut request = http.get(format!("{}{path}", hub.trim_end_matches('/')));
    for (name, value) in headers.pairs() {
        request = request.header(name, value);
    }
    Ok(request.send().await?)
}

async fn pair(
    hub: &str,
    name: &str,
    surface: serde_json::Value,
    dir: &Path,
    poll: Duration,
) -> anyhow::Result<()> {
    let key = EndpointKey::load_or_create(dir)?;
    let http = client()?;
    let nonce = random_bytes::<32>();
    let response = http
        .post(format!("{}{PAIRINGS_PATH}", hub.trim_end_matches('/')))
        .json(&StartPairing {
            device_name: name.to_string(),
            public_key: key.public_b64(),
            surface,
            nonce: b64(&nonce),
        })
        .send()
        .await
        .context("reaching the hub")?;
    if !response.status().is_success() {
        bail!(
            "the hub refused to pair ({}): {}",
            response.status(),
            response.text().await.unwrap_or_default()
        );
    }
    let started: PairingStarted = response.json().await.context("the hub's answer")?;
    let hub_nonce =
        b64_fixed::<32>(&started.hub_nonce).context("the hub's nonce is not 32 bytes")?;
    let code = pairing_code(&key.public_bytes(), &nonce, &hub_nonce, &started.pairing_id);
    // The one line a screenless device reads out through its speaker.
    outln!("Pairing code: {code}")?;
    outln!(
        "Type it on a trusted device to pair \"{name}\" (pairing {}, until {}).",
        started.pairing_id,
        started.expires_at
    )?;

    let path = format!("{PAIRINGS_PATH}/{}", started.pairing_id);
    loop {
        let response = signed_get(&http, hub, &path, &key, &started.pairing_id).await?;
        if !response.status().is_success() {
            bail!(
                "the hub refused the pairing's status ({}): {}",
                response.status(),
                response.text().await.unwrap_or_default()
            );
        }
        let status: PairingStatus = response.json().await?;
        match status.state {
            PairingState::Pending => tokio::time::sleep(poll).await,
            PairingState::Paired => {
                let endpoint_id = status.endpoint_id.context("paired without an endpoint id")?;
                let record = PairingRecord {
                    hub: hub.to_string(),
                    pairing_id: started.pairing_id.clone(),
                    endpoint_id: Some(endpoint_id.clone()),
                };
                std::fs::write(dir.join(STATE_FILE), serde_json::to_vec_pretty(&record)?)?;
                outln!("Paired as {endpoint_id}.")?;
                return Ok(());
            }
            PairingState::Cancelled => bail!("the pairing was cancelled or expired; start again"),
        }
    }
}

async fn status(dir: &Path) -> anyhow::Result<()> {
    let record: PairingRecord = serde_json::from_slice(
        &std::fs::read(dir.join(STATE_FILE)).context("this endpoint has not been paired")?,
    )?;
    let key = EndpointKey::load_or_create(dir)?;
    // A paired endpoint signs as its endpoint id, which the hub checks
    // against its registry.
    let signer = record.endpoint_id.as_deref().unwrap_or(&record.pairing_id);
    let path = format!("{PAIRINGS_PATH}/{}", record.pairing_id);
    let response = signed_get(&client()?, &record.hub, &path, &key, signer).await?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("not paired: the hub refused this endpoint's key");
    }
    if !response.status().is_success() {
        bail!(
            "the hub answered {}: {}",
            response.status(),
            response.text().await.unwrap_or_default()
        );
    }
    let status: PairingStatus = response.json().await?;
    outln!("{}", serde_json::to_string(&status)?)?;
    Ok(())
}
