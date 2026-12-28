// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The paired link to the hub (`specs/Voice-Apps.md` § "Pairing and signed
//! requests", § Health, § "Endpoints too slow for a spotter").
//!
//! [`HubLink`] is what the service needs from the hub: send a chunk, beat,
//! read its config entry. [`HttpHub`] is the real one: every request signed
//! with the device key ([`ah_voice_endpoint::request::sign`]) as the
//! endpoint id the hub paired, over the TLS the hub link decides
//! ([`crate::tls`]). [`pair`] is the pairing flow for a board, which keeps
//! the same state files as `ah voice endpoint pair`.

use std::path::Path;
use std::time::Duration;

use ah_voice_endpoint::config::ConfigAnswer;
use ah_voice_endpoint::heartbeat::{self, Heartbeat, HeartbeatAck};
// `HubLink` is this module's trait; the parsed link is `LinkText`.
use ah_voice_endpoint::hub_link::{HubLink as LinkText, HubTrust};
use ah_voice_endpoint::key::EndpointKey;
use ah_voice_endpoint::segment::{self, ChunkPlace};
use ah_voice_endpoint::wire::{
    AlreadyPaired, PAIRINGS_PATH, PairingStarted, PairingState, PairingStatus, StartPairing,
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

/// The hub, from its link ([`LinkText::parse`]): where requests go, and how
/// its certificate is verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubUrl {
    /// `http(s)://host[:port]`, without the link's mark.
    pub base: String,
    pub https: bool,
    pub loopback: bool,
    pub link: LinkText,
}

impl HubUrl {
    /// Parse a hub link: `https://<host>[:<port>]` with `#fp=<fingerprint>`
    /// or `#public`, or `http://<loopback address>[:<port>]`.
    pub fn parse(link: &str) -> Result<Self, String> {
        let link = LinkText::parse(link).map_err(|refusal| refusal.to_string())?;
        let loopback = *link.trust() == HubTrust::Loopback;
        Ok(Self {
            base: link.base().to_string(),
            https: !loopback,
            loopback,
            link,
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
    /// None when the hub answered the start with the endpoint id of a key
    /// already paired, and in a record `ah voice endpoint pair` wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_id: Option<String>,
    pub endpoint_id: Option<String>,
}

impl PairingRecord {
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(dir.join(STATE_FILE))
            .map_err(|e| anyhow::anyhow!("this endpoint has not been paired ({e})"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

fn agent(hub: &HubUrl) -> ureq::Agent {
    crate::tls::agent_builder(hub.link.trust()).build()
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
            agent: agent(&url),
            url,
            endpoint_id,
            key,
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
/// signed requests", steps 1-5): make or load the key in `dir`, ask the hub
/// (signed as the key it sends), hand the 6-digit code to `announce` (a
/// screenless board reads it out), and wait for the user's confirmation on a
/// trusted device. A key the hub already holds is told its endpoint id at
/// once. Writes [`STATE_FILE`] and returns the endpoint id.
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
    let agent = agent(hub);
    let nonce = random_bytes::<32>();
    let public_key = key.public_b64();
    let body = serde_json::to_vec(&StartPairing {
        device_name: name.to_string(),
        public_key: public_key.clone(),
        surface,
        nonce: b64(&nonce),
    })?;
    // The start has no id yet: it signs as the key it sends.
    let headers = ah_voice_endpoint::request::sign(
        key.signer(),
        &public_key,
        "POST",
        PAIRINGS_PATH,
        &body,
        chrono::Utc::now(),
    );
    let mut request = agent
        .post(&format!("{}{PAIRINGS_PATH}", hub.base))
        .set("content-type", "application/json");
    for (n, v) in headers.pairs() {
        request = request.set(n, v);
    }
    let response = request
        .send_bytes(&body)
        .map_err(|e| anyhow::anyhow!("the hub refused to pair: {}", status_error(e)))?;
    if response.status() == 200 {
        let paired: AlreadyPaired = response.into_json()?;
        write_record(dir, hub, None, &paired.endpoint_id)?;
        return Ok(paired.endpoint_id);
    }
    let started: PairingStarted = response.into_json()?;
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
                write_record(dir, hub, Some(&started.pairing_id), &endpoint_id)?;
                return Ok(endpoint_id);
            }
            PairingState::Cancelled => {
                anyhow::bail!("the pairing was cancelled or expired; start again")
            }
        }
    }
}

fn write_record(
    dir: &Path,
    hub: &HubUrl,
    pairing_id: Option<&str>,
    endpoint_id: &str,
) -> anyhow::Result<()> {
    let record = PairingRecord {
        // The link with its mark, so every later connection is verified alike.
        hub: hub.link.to_string(),
        pairing_id: pairing_id.map(str::to_string),
        endpoint_id: Some(endpoint_id.to_string()),
    };
    std::fs::write(dir.join(STATE_FILE), serde_json::to_vec_pretty(&record)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    use ah_voice_endpoint::request::{self, SignedHeaders};

    use super::*;

    /// A one-request hub on loopback http: reads the start, answers it with
    /// `status` and `body`, and hands back the request's head and body.
    fn one_request_hub(
        status: u16,
        body: &'static str,
    ) -> (HubUrl, std::thread::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = HubUrl::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let length: usize = head
                .lines()
                .find_map(|l| {
                    let (n, v) = l.split_once(':')?;
                    n.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
                })
                .unwrap_or(0);
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            (head, request_body)
        });
        (url, handle)
    }

    fn header(head: &str, name: &str) -> String {
        head.lines()
            .find_map(|l| {
                let (n, v) = l.split_once(':')?;
                n.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
            .unwrap_or_else(|| panic!("no {name} header in {head}"))
    }

    #[test]
    fn the_start_is_signed_as_the_key_it_sends() {
        let (url, hub) = one_request_hub(200, r#"{"endpointId":"ep-8"}"#);
        let dir = tempfile::tempdir().unwrap();
        pair(
            &url,
            "kitchen board",
            serde_json::json!({}),
            dir.path(),
            Duration::ZERO,
            |_, _| {},
        )
        .unwrap();
        let (head, body) = hub.join().unwrap();
        assert!(
            head.starts_with(&format!("POST {PAIRINGS_PATH} ")),
            "{head}"
        );
        let start: StartPairing = serde_json::from_slice(&body).unwrap();
        let headers = SignedHeaders {
            endpoint: header(&head, request::HEADER_ENDPOINT),
            timestamp: header(&head, request::HEADER_TIMESTAMP),
            nonce: header(&head, request::HEADER_NONCE),
            signature: header(&head, request::HEADER_SIGNATURE),
        };
        assert_eq!(
            headers.endpoint, start.public_key,
            "X-AH-Endpoint is the key in the body"
        );
        let key = EndpointKey::load_or_create(dir.path()).unwrap();
        assert_eq!(start.public_key, key.public_b64());
        request::verify(
            &key.verifier(),
            &headers,
            "POST",
            PAIRINGS_PATH,
            &body,
            chrono::Utc::now(),
        )
        .expect("the start's signature verifies with the key it sends");
    }

    #[test]
    fn a_paired_key_is_told_its_endpoint_id_at_the_start() {
        // The hub answers once and closes: a status poll would fail.
        let (url, hub) = one_request_hub(200, r#"{"endpointId":"ep-7"}"#);
        let dir = tempfile::tempdir().unwrap();
        let mut announced = false;
        let id = pair(
            &url,
            "kitchen board",
            serde_json::json!({}),
            dir.path(),
            Duration::ZERO,
            |_, _| announced = true,
        )
        .unwrap();
        hub.join().unwrap();
        assert_eq!(id, "ep-7");
        assert!(!announced, "no code is shown for a key already paired");
        let record = PairingRecord::load(dir.path()).unwrap();
        assert_eq!(record.endpoint_id.as_deref(), Some("ep-7"));
        assert_eq!(record.pairing_id, None);
        assert_eq!(record.hub, url.base);
    }

    #[test]
    fn a_record_written_by_ah_voice_endpoint_pair_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(STATE_FILE),
            r#"{"hub":"http://127.0.0.1:9","endpointId":"ep-9"}"#,
        )
        .unwrap();
        let record = PairingRecord::load(dir.path()).unwrap();
        assert_eq!(record.endpoint_id.as_deref(), Some("ep-9"));
        assert_eq!(record.pairing_id, None);
    }

    #[test]
    fn a_hub_is_https_with_a_mark_or_loopback_http() {
        let fp = "0123456789abcdef".repeat(4);
        let ok = |u: &str| HubUrl::parse(u).unwrap().allows_vad_forward();
        assert!(ok(&format!("https://hub.example:8443#fp={fp}")));
        assert!(ok("https://hub.example#public"));
        assert!(ok("http://127.0.0.1:8080"));
        assert!(ok("http://[::1]:3000"));
        let url = HubUrl::parse(&format!("https://192.168.1.5:8443#fp={fp}")).unwrap();
        assert_eq!(url.base, "https://192.168.1.5:8443");
        assert!(url.https && !url.loopback);
        assert_eq!(
            url.link.to_string(),
            format!("https://192.168.1.5:8443#fp={fp}")
        );
        for bad in [
            "http://hub.example:8080",
            "http://192.168.1.5:8080",
            "https://hub.example:8443",
            "hub.example",
            "https://a/b#public",
        ] {
            assert!(HubUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_plain_http_hub_never_gets_a_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let key = EndpointKey::load_or_create(dir.path()).unwrap();
        // Nothing listens there: the refusal must come before any connect.
        // No link parses to this; the guard stays for a caller that builds
        // one by hand.
        let mut url = HubUrl::parse("http://127.0.0.1:9").unwrap();
        url.base = "http://hub.example:9".into();
        url.loopback = false;
        let mut hub = HttpHub::new(url, "ep-1".into(), key);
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
