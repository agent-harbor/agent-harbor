// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah voice endpoint`: the endpoint side of voice endpoint pairing
//! (`specs/Voice-Apps.md` § "Pairing and signed requests";
//! `specs/REST-Service/API.md` "Voice endpoints"; milestone VA-I1).
//!
//! - `pair` makes the endpoint's key on first start (step 1), asks the hub to
//!   pair, signed with that key (step 2), derives and prints the code for the
//!   user to type on a trusted device (step 3), and asks about the pairing,
//!   signed, until it is decided (step 5). A hub that has the key paired
//!   already answers with the endpoint id at once, and there is no code. On
//!   success it records the hub and the endpoint id in its state directory.
//! - `status` asks the hub for the endpoint's configuration, signed: it prints
//!   the state, or says why the hub refused. Only the reason `not_paired` means
//!   that the endpoint is not paired.
//!
//! Both reach the hub only as its link says (`ah_voice_endpoint::hub_link`),
//! with the check every endpoint shares (`ah_voice_endpoint::hub_tls`):
//! against the hub's own CA, against public roots built into this program, or
//! over plain http on this machine. The machine's own store of roots is never
//! asked.
//!
//! The state directory holds `endpoint-key` (mode 0600) and `endpoint.json`;
//! it defaults to `voice-endpoint/` in the user's configuration directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_voice_endpoint::code::pairing_code;
use ah_voice_endpoint::hub_link::HubLink;
use ah_voice_endpoint::hub_tls;
use ah_voice_endpoint::key::EndpointKey;
use ah_voice_endpoint::request::RequestRefusal;
use ah_voice_endpoint::wire::{
    AlreadyPaired, PAIRINGS_PATH, PairingStarted, PairingState, PairingStatus, StartPairing,
};
use ah_voice_endpoint::{b64, b64_fixed, random_bytes};
use anyhow::{Context as _, bail};
use clap::Subcommand;
use reqwest::{Method, StatusCode};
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
        /// The hub link that "Add a device" shows, for example
        /// https://hub.example:8443#fp=<fingerprint>; for a hub on this
        /// machine http://127.0.0.1:<port>
        #[arg(long, value_name = "LINK")]
        hub: HubLink,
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
    /// The hub link, with its mark.
    hub: String,
    endpoint_id: String,
}

/// Keep the pairing for `status`, and say so.
fn record_pairing(dir: &Path, hub: &HubLink, endpoint_id: String) -> anyhow::Result<()> {
    let record = PairingRecord {
        hub: hub.to_string(),
        endpoint_id,
    };
    std::fs::write(dir.join(STATE_FILE), serde_json::to_vec_pretty(&record)?)?;
    outln!("Paired as {}.", record.endpoint_id)?;
    Ok(())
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

/// The hub as its link names it, and the client that verifies it that way.
struct Hub {
    link: HubLink,
    http: reqwest::Client,
}

impl Hub {
    fn new(link: HubLink) -> anyhow::Result<Self> {
        // The link names the hub itself: neither a proxy nor a redirect may
        // put another server in its place.
        let direct = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let http = match hub_tls::client_config(link.trust(), provider) {
            Some(config) => direct.use_preconfigured_tls(Arc::unwrap_or_clone(config)),
            // Plain http on this machine.
            None => direct,
        }
        .build()?;
        Ok(Self { link, http })
    }

    /// Send a request signed with the endpoint's key, as `signer`. `body` is
    /// JSON, or empty.
    async fn signed(
        &self,
        method: Method,
        path: &str,
        key: &EndpointKey,
        signer: &str,
        body: Vec<u8>,
    ) -> anyhow::Result<reqwest::Response> {
        let headers = ah_voice_endpoint::request::sign(
            key.signer(),
            signer,
            method.as_str(),
            path,
            &body,
            chrono::Utc::now(),
        );
        let mut request = self.http.request(method, format!("{}{path}", self.link.base()));
        if !body.is_empty() {
            request = request.header(reqwest::header::CONTENT_TYPE, "application/json").body(body);
        }
        for (name, value) in headers.pairs() {
            request = request.header(name, value);
        }
        // When the certificate is refused, the cause says why.
        request
            .send()
            .await
            .with_context(|| format!("reaching the hub at {}", self.link.base()))
    }
}

async fn pair(
    link: &HubLink,
    name: &str,
    surface: serde_json::Value,
    dir: &Path,
    poll: Duration,
) -> anyhow::Result<()> {
    let key = EndpointKey::load_or_create(dir)?;
    let hub = Hub::new(link.clone())?;
    let nonce = random_bytes::<32>();
    let start = serde_json::to_vec(&StartPairing {
        device_name: name.to_string(),
        public_key: key.public_b64(),
        surface,
        nonce: b64(&nonce),
    })?;
    // With no id yet, the endpoint signs as its key.
    let response = hub.signed(Method::POST, PAIRINGS_PATH, &key, &key.public_b64(), start).await?;
    if !response.status().is_success() {
        bail!(
            "the hub refused to pair ({}): {}",
            response.status(),
            response.text().await.unwrap_or_default()
        );
    }
    if response.status() == StatusCode::OK {
        let paired: AlreadyPaired = response.json().await.context("the hub's answer")?;
        return record_pairing(dir, &hub.link, paired.endpoint_id);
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
        let response =
            hub.signed(Method::GET, &path, &key, &started.pairing_id, Vec::new()).await?;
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
                return record_pairing(dir, &hub.link, endpoint_id);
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
    // The configuration is the one thing a paired endpoint reads from the hub.
    let path = format!("/api/v1/voice/endpoints/{}/config", record.endpoint_id);
    let link = record.hub.parse::<HubLink>().context("the recorded hub")?;
    let response = Hub::new(link)?
        .signed(Method::GET, &path, &key, &record.endpoint_id, Vec::new())
        .await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        let refused: serde_json::Value = response.json().await.unwrap_or_default();
        let code = refused["code"].as_str().unwrap_or("no reason given");
        if code == RequestRefusal::Unpaired.code() {
            bail!("not paired: the hub does not know this endpoint; pair it again");
        }
        bail!(
            "the hub refused this endpoint's request ({code}): {}",
            refused["error"].as_str().unwrap_or_default()
        );
    }
    if !response.status().is_success() {
        bail!(
            "the hub answered {}: {}",
            response.status(),
            response.text().await.unwrap_or_default()
        );
    }
    let status = PairingStatus {
        state: PairingState::Paired,
        endpoint_id: Some(record.endpoint_id),
    };
    outln!("{}", serde_json::to_string(&status)?)?;
    Ok(())
}
