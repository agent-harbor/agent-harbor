// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The paired link to the hub (`specs/Voice-Apps.md` § "Pairing and signed
//! requests", § Health, § "Endpoints too slow for a spotter").
//!
//! [`HubLink`] is what the service needs from the hub: send a chunk, beat,
//! read its config entry. [`HttpHub`] is the real one: every request signed
//! with the device key ([`ah_voice_endpoint::request::sign`]) as the
//! endpoint id the hub paired. [`pair`] is the pairing flow for a board,
//! which keeps the same state files as `ah voice endpoint pair`.

use std::path::Path;
use std::time::Duration;

use ah_voice_endpoint::config::ConfigAnswer;
use ah_voice_endpoint::heartbeat::{self, Heartbeat, HeartbeatAck};
use ah_voice_endpoint::key::EndpointKey;
use ah_voice_endpoint::segment::{self, ChunkPlace};
use ah_voice_endpoint::wire::{
    PAIRINGS_PATH, PairingStarted, PairingState, PairingStatus, StartPairing,
};
use ah_voice_endpoint::{b64, b64_fixed, code::pairing_code, random_bytes};
use serde::{Deserialize, Serialize};

/// Why a request to the hub failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("the hub is unreachable: {0}")]
    Unreachable(String),
    #[error("the hub refused ({status}): {body}")]
    Refused { status: u16, body: String },
    #[error("the hub's answer is invalid: {0}")]
    Invalid(String),
}

/// What the service needs from the hub.
pub trait HubLink: Send {
    fn send_chunk(&mut self, place: &ChunkPlace, samples: &[i16]) -> Result<(), LinkError>;
    fn heartbeat(&mut self, beat: &Heartbeat) -> Result<HeartbeatAck, LinkError>;
    fn config(&mut self) -> Result<ConfigAnswer, LinkError>;
}

/// The hub's base URL, and whether it is reached over an encrypted link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubUrl {
    pub base: String,
    pub https: bool,
    pub loopback: bool,
}

impl HubUrl {
    /// Parse `http(s)://host[:port][/]`.
    pub fn parse(url: &str) -> Result<Self, String> {
        let url = url.trim().trim_end_matches('/');
        let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(format!(
                "{url}: the hub URL must start with https:// or http://"
            ));
        };
        if rest.is_empty() || rest.contains('/') || rest.contains('@') {
            return Err(format!("{url}: give the hub's scheme, host and port only"));
        }
        let host = if let Some(v6) = rest.strip_prefix('[') {
            v6.split(']').next().unwrap_or("")
        } else {
            rest.split(':').next().unwrap_or("")
        };
        let loopback = host == "localhost"
            || host == "::1"
            || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback());
        Ok(Self {
            base: url.to_string(),
            https,
            loopback,
        })
    }

    /// Whether VAD-forward segments may go to this hub: only over https, or
    /// on the endpoint's own loopback address.
    pub fn allows_vad_forward(&self) -> bool {
        self.https || self.loopback
    }
}

/// Why VAD-forward cannot run against a plain-http hub (the heartbeat's
/// `cannotListen`).
pub const NEEDS_HTTPS: &str =
    "vad-forward sends speech no trigger asked for, so it needs an https hub";

/// The pairing record, shared with `ah voice endpoint pair`.
pub const STATE_FILE: &str = "endpoint.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingRecord {
    pub hub: String,
    pub pairing_id: String,
    pub endpoint_id: Option<String>,
}

impl PairingRecord {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(dir.join(STATE_FILE))
            .map_err(|e| anyhow::anyhow!("this endpoint has not been paired ({e})"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build()
}

fn status_error(e: ureq::Error) -> LinkError {
    match e {
        ureq::Error::Status(status, response) => LinkError::Refused {
            status,
            body: response.into_string().unwrap_or_default(),
        },
        ureq::Error::Transport(t) => LinkError::Unreachable(t.to_string()),
    }
}

/// The real hub, over HTTP(S).
pub struct HttpHub {
    url: HubUrl,
    endpoint_id: String,
    key: EndpointKey,
    agent: ureq::Agent,
}

impl HttpHub {
    pub fn new(url: HubUrl, endpoint_id: String, key: EndpointKey) -> Self {
        Self {
            url,
            endpoint_id,
            key,
            agent: agent(),
        }
    }

    /// The paired endpoint in `dir`.
    pub fn from_state_dir(dir: &Path) -> anyhow::Result<Self> {
        let record = PairingRecord::load(dir)?;
        let endpoint_id = record
            .endpoint_id
            .ok_or_else(|| anyhow::anyhow!("the pairing was never confirmed"))?;
        let url = HubUrl::parse(&record.hub).map_err(anyhow::Error::msg)?;
        Ok(Self::new(
            url,
            endpoint_id,
            EndpointKey::load_or_create(dir)?,
        ))
    }

    pub fn url(&self) -> &HubUrl {
        &self.url
    }

    pub fn endpoint_id(&self) -> &str {
        &self.endpoint_id
    }

    fn signed(
        &self,
        method: &str,
        path_and_query: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<ureq::Response, LinkError> {
        let headers = ah_voice_endpoint::request::sign(
            self.key.signer(),
            &self.endpoint_id,
            method,
            path_and_query,
            body,
            chrono::Utc::now(),
        );
        let mut request = self.agent.request(method, &format!("{}{path_and_query}", self.url.base));
        for (name, value) in headers.pairs() {
            request = request.set(name, value);
        }
        if let Some(ct) = content_type {
            request = request.set("content-type", ct);
        }
        let result = if method == "GET" {
            request.call()
        } else {
            request.send_bytes(body)
        };
        result.map_err(status_error)
    }
}

impl HubLink for HttpHub {
    fn send_chunk(&mut self, place: &ChunkPlace, samples: &[i16]) -> Result<(), LinkError> {
        if !self.url.allows_vad_forward() {
            // Never sent, whatever the caller decided.
            return Err(LinkError::Refused {
                status: 0,
                body: NEEDS_HTTPS.to_string(),
            });
        }
        let path = format!("{}?{}", segment::path(&self.endpoint_id), place.query());
        self.signed(
            "POST",
            &path,
            Some(segment::CONTENT_TYPE),
            &segment::encode_pcm(samples),
        )?;
        Ok(())
    }

    fn heartbeat(&mut self, beat: &Heartbeat) -> Result<HeartbeatAck, LinkError> {
        let body = serde_json::to_vec(beat).map_err(|e| LinkError::Invalid(e.to_string()))?;
        let response = self.signed(
            "POST",
            &heartbeat::path(&self.endpoint_id),
            Some("application/json"),
            &body,
        )?;
        response.into_json().map_err(|e| LinkError::Invalid(e.to_string()))
    }

    fn config(&mut self) -> Result<ConfigAnswer, LinkError> {
        let path = format!("/api/v1/voice/endpoints/{}/config", self.endpoint_id);
        let response = self.signed("GET", &path, None, b"")?;
        let answer: ConfigAnswer =
            response.into_json().map_err(|e| LinkError::Invalid(e.to_string()))?;
        answer.check().map_err(|e| LinkError::Invalid(e.0))?;
        Ok(answer)
    }
}

/// Pair this board with the hub at `hub` (Voice-Apps.md § "Pairing and
/// signed requests", steps 1-5): make or load the key in `dir`, ask the hub,
/// hand the 6-digit code to `announce` (a screenless board reads it out),
/// and wait for the user's confirmation on a trusted device. Writes
/// [`STATE_FILE`] and returns the endpoint id.
pub fn pair(
    hub: &HubUrl,
    name: &str,
    surface: serde_json::Value,
    dir: &Path,
    poll: Duration,
    mut announce: impl FnMut(&str, &PairingStarted),
) -> anyhow::Result<String> {
    std::fs::create_dir_all(dir)?;
    let key = EndpointKey::load_or_create(dir)?;
    let agent = agent();
    let nonce = random_bytes::<32>();
    let started: PairingStarted = agent
        .post(&format!("{}{PAIRINGS_PATH}", hub.base))
        .send_json(&StartPairing {
            device_name: name.to_string(),
            public_key: key.public_b64(),
            surface,
            nonce: b64(&nonce),
        })
        .map_err(|e| anyhow::anyhow!("the hub refused to pair: {}", status_error(e)))?
        .into_json()?;
    let hub_nonce = b64_fixed::<32>(&started.hub_nonce)
        .ok_or_else(|| anyhow::anyhow!("the hub's nonce is not 32 bytes"))?;
    let code = pairing_code(&key.public_bytes(), &nonce, &hub_nonce, &started.pairing_id);
    announce(&code, &started);

    let path = format!("{PAIRINGS_PATH}/{}", started.pairing_id);
    loop {
        let headers = ah_voice_endpoint::request::sign(
            key.signer(),
            &started.pairing_id,
            "GET",
            &path,
            b"",
            chrono::Utc::now(),
        );
        let mut request = agent.get(&format!("{}{path}", hub.base));
        for (n, v) in headers.pairs() {
            request = request.set(n, v);
        }
        let status: PairingStatus = request
            .call()
            .map_err(|e| anyhow::anyhow!("the pairing's status: {}", status_error(e)))?
            .into_json()?;
        match status.state {
            PairingState::Pending => std::thread::sleep(poll),
            PairingState::Paired => {
                let endpoint_id = status
                    .endpoint_id
                    .ok_or_else(|| anyhow::anyhow!("paired without an endpoint id"))?;
                let record = PairingRecord {
                    hub: hub.base.clone(),
                    pairing_id: started.pairing_id.clone(),
                    endpoint_id: Some(endpoint_id.clone()),
                };
                std::fs::write(dir.join(STATE_FILE), serde_json::to_vec_pretty(&record)?)?;
                return Ok(endpoint_id);
            }
            PairingState::Cancelled => {
                anyhow::bail!("the pairing was cancelled or expired; start again")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_forward_needs_https_or_loopback() {
        let ok = |u: &str| HubUrl::parse(u).unwrap().allows_vad_forward();
        assert!(ok("https://hub.example:8443"));
        assert!(ok("https://hub.example/"));
        assert!(ok("http://127.0.0.1:8080"));
        assert!(ok("http://127.8.9.1"));
        assert!(ok("http://localhost:3000"));
        assert!(ok("http://[::1]:3000"));
        assert!(!ok("http://hub.example:8080"));
        assert!(!ok("http://192.168.1.5:8080"));
        assert!(!ok("http://127.0.0.1.example"));
        assert!(!ok("http://localhost.example"));
        for bad in [
            "hub.example",
            "ftp://hub",
            "https://",
            "https://a/b",
            "https://u@hub",
        ] {
            assert!(HubUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_plain_http_hub_never_gets_a_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let key = EndpointKey::load_or_create(dir.path()).unwrap();
        // Nothing listens there: the refusal must come before any connect.
        let mut hub = HttpHub::new(
            HubUrl::parse("http://hub.example:9").unwrap(),
            "ep-1".into(),
            key,
        );
        let place = ChunkPlace {
            segment: 0,
            chunk: 0,
            start: chrono::Utc::now(),
            last: true,
        };
        assert_eq!(
            hub.send_chunk(&place, &[0; 320]),
            Err(LinkError::Refused {
                status: 0,
                body: NEEDS_HTTPS.into()
            })
        );
    }
}
