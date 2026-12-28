// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's side of voice endpoint pairing (`specs/Voice-Apps.md` §
//! "Pairing and signed requests"; `specs/REST-Service/API.md` "Voice
//! endpoints"; milestone VA-I1).
//!
//! - **Waiting pairings** live here, in memory: an endpoint's request (step 2)
//!   makes one with a hub nonce and a 5-minute expiry; at most
//!   [`MAX_WAITING_PER_SOURCE`] wait from one source address. A user's typed
//!   code (step 4) pairs it, and three wrong codes cancel it. A decided pairing
//!   is kept for [`DECIDED_KEPT`] so the endpoint can learn the outcome
//!   (step 5). A hub restart forgets waiting pairings; the endpoint starts
//!   again.
//! - **Paired endpoints** are the registry in the database
//!   (`ah_local_db::VoiceEndpointStore`), keyed by their pinned public key.
//! - **Signed requests** (step 6) are verified by [`ah_voice_endpoint::request`];
//!   the replay window is kept here, per endpoint or pairing.
//! - **`voice-endpoints.toml`** gets the endpoint's entry when it is paired
//!   ([`write_endpoint_entry`]); unpairing leaves it.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use ah_vault_crypto::sign::ProvenanceVerifier;
use ah_voice_endpoint::code::{code_matches, pairing_code};
use ah_voice_endpoint::config::{
    ConfigAnswer, ConfigError, EndpointEntry, ListenTrigger, VoiceEndpointsFile,
};
use ah_voice_endpoint::heartbeat::{Heartbeat, ListeningState};
use ah_voice_endpoint::request::{NonceWindow, RequestRefusal, SignedHeaders};
use ah_voice_endpoint::segment::ChunkPlace;
use ah_voice_endpoint::wire::PairingState;
use ah_voice_endpoint::{b64, b64_fixed, random_bytes};
use chrono::{DateTime, Duration, Utc};

use crate::voice_segments::{RingRefusal, SegmentRing};
use crate::voice_spotter::{
    DiscardExcerpts, ExcerptCutter, ExcerptSink, NoTriggers, Spotter, StubSpotter, TriggerSource,
    context_of,
};
use crate::voice_surfaces::{SurfaceCapabilities, SurfaceKind};

/// How long a pairing waits for the user's code.
pub const PAIRING_LIFETIME: Duration = Duration::minutes(5);
/// How long a decided pairing is kept so the endpoint can learn the outcome.
pub const DECIDED_KEPT: Duration = Duration::minutes(10);
/// Pairings that may wait from one source address.
pub const MAX_WAITING_PER_SOURCE: usize = 5;
/// Pairings kept in all (waiting and decided), a memory bound on the hub
/// whatever the number of source addresses.
pub const MAX_KEPT: usize = 256;
/// Wrong codes that cancel a pairing.
pub const MAX_WRONG_CODES: u8 = 3;
/// The longest device name or room.
pub const MAX_NAME_CHARS: usize = 64;
/// Nonces remembered per endpoint within the clock window.
const NONCES_PER_ENDPOINT: usize = 1024;
/// How many unpaired endpoint ids are remembered, so that a request verified
/// just before its endpoint was unpaired puts nothing back.
const FORGOTTEN_KEPT: usize = 256;
/// How often held audio is dropped by the hub's clock, also for endpoints
/// that fell silent.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The voice-endpoint config file's name in the user's configuration
/// directory (Voice-Apps.md § Endpoint configuration).
pub const CONFIG_FILE: &str = "voice-endpoints.toml";

/// Why a pairing route refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingRefusal {
    #[error("{0}")]
    Invalid(String),
    #[error("too many pairings are waiting from this address")]
    TooManyWaiting,
    #[error("the hub has too many pairings waiting")]
    HubFull,
    #[error("no such pairing")]
    Unknown,
    #[error("the pairing has expired or was cancelled")]
    Gone,
    #[error("wrong code")]
    WrongCode { cancelled: bool },
    #[error("the pairing is already decided")]
    AlreadyDecided,
    /// The signed request that asks to pair was received before.
    #[error("the request was already used")]
    Replayed,
}

/// One pairing, waiting or decided.
#[derive(Debug, Clone, PartialEq)]
pub struct Pairing {
    pub id: String,
    pub device_name: String,
    pub public_key: [u8; 32],
    pub surface: SurfaceCapabilities,
    pub source: IpAddr,
    pub expires_at: DateTime<Utc>,
    code: String,
    /// The nonce of the signed request that started it. A pairing is kept
    /// longer than a request's clock window, so the request cannot be replayed.
    start_nonce: String,
    wrong_codes: u8,
    pub state: PairingState,
    pub endpoint_id: Option<String>,
    decided_at: Option<DateTime<Utc>>,
}

impl Pairing {
    fn waiting(&self, now: DateTime<Utc>) -> bool {
        self.state == PairingState::Pending && now < self.expires_at
    }

    /// Whether the hub may forget it.
    fn stale(&self, now: DateTime<Utc>) -> bool {
        match self.decided_at {
            Some(at) => now - at > DECIDED_KEPT,
            None => now >= self.expires_at + DECIDED_KEPT,
        }
    }

    /// The state the endpoint is told: an expired, undecided pairing is
    /// cancelled.
    pub fn state_at(&self, now: DateTime<Utc>) -> PairingState {
        if self.state == PairingState::Pending && now >= self.expires_at {
            PairingState::Cancelled
        } else {
            self.state
        }
    }

    /// The pinned key, as the registry stores it.
    pub fn public_key_b64(&self) -> String {
        b64(&self.public_key)
    }

    /// Whether the request signed by `public_key` with `nonce` started it.
    fn started_by(&self, public_key: &[u8; 32], nonce: &str) -> bool {
        self.public_key == *public_key && self.start_nonce == nonce
    }
}

/// A received endpoint request, as its signature covers it.
#[derive(Debug, Clone, Copy)]
pub struct SignedRequest<'a> {
    pub headers: &'a SignedHeaders,
    pub method: &'a str,
    pub path_and_query: &'a str,
    pub body: &'a [u8],
}

/// What an endpoint's pairing request carries, checked.
#[derive(Debug, Clone)]
pub struct PairingRequest {
    pub device_name: String,
    pub public_key: [u8; 32],
    pub endpoint_nonce: [u8; 32],
    pub surface: SurfaceCapabilities,
}

impl PairingRequest {
    /// Check the request's fields (`specs/REST-Service/API.md` "Voice
    /// endpoints"). The surface's kind is `endpoint` (it is set when left out;
    /// any other kind is refused).
    pub fn parse(body: &ah_voice_endpoint::wire::StartPairing) -> Result<Self, PairingRefusal> {
        let device_name = checked_name("deviceName", &body.device_name)?;
        let public_key = b64_fixed::<32>(&body.public_key).ok_or_else(|| {
            PairingRefusal::Invalid("publicKey must be 32 bytes, base64url".into())
        })?;
        ProvenanceVerifier::from_bytes(public_key)
            .map_err(|_| PairingRefusal::Invalid("publicKey is not an Ed25519 key".into()))?;
        let endpoint_nonce = b64_fixed::<32>(&body.nonce)
            .ok_or_else(|| PairingRefusal::Invalid("nonce must be 32 bytes, base64url".into()))?;
        let mut surface: SurfaceCapabilities = serde_json::from_value(body.surface.clone())
            .map_err(|e| PairingRefusal::Invalid(format!("surface: {e}")))?;
        match surface.kind {
            None => surface.kind = Some(SurfaceKind::Endpoint),
            Some(SurfaceKind::Endpoint) => {}
            Some(_) => {
                return Err(PairingRefusal::Invalid(
                    "surface.kind must be \"endpoint\"".into(),
                ));
            }
        }
        Ok(Self {
            device_name,
            public_key,
            endpoint_nonce,
            surface,
        })
    }
}

/// A device name or room: trimmed, 1 to [`MAX_NAME_CHARS`] characters, no
/// control characters or quotes (it becomes a TOML key and is shown to the
/// user).
pub fn checked_name(field: &str, value: &str) -> Result<String, PairingRefusal> {
    let v = value.trim();
    if v.is_empty()
        || v.chars().count() > MAX_NAME_CHARS
        || v.chars().any(|c| c.is_control() || c == '"' || c == '\\')
    {
        return Err(PairingRefusal::Invalid(format!(
            "{field} must be 1 to {MAX_NAME_CHARS} characters, without control characters, quotes or backslashes"
        )));
    }
    Ok(v.to_string())
}

/// The hub's waiting and decided pairings, and the replay window of signed
/// requests.
#[derive(Debug)]
pub struct VoiceEndpoints {
    pairings: Mutex<HashMap<String, Pairing>>,
    nonces: Mutex<NonceWindow>,
    /// Where `voice-endpoints.toml` is; `None` resolves the user's
    /// configuration directory when it is written.
    config_dir: Option<PathBuf>,
    /// Each paired endpoint's latest heartbeat and VAD-forward ring, in
    /// memory only (Voice-Apps.md § Health, § "Endpoints too slow for a
    /// spotter").
    live: Arc<Mutex<HashMap<String, LiveEndpoint>>>,
    /// The endpoints unpaired last, newest last; taken after `live`.
    forgotten: Mutex<VecDeque<String>>,
    /// Drops held audio 30 s after it arrived, by the hub's clock; started
    /// with the first ring, and ended when this is dropped.
    sweeper: OnceLock<()>,
    sweep_every: std::time::Duration,
    /// Scans VAD-forward chunks. Until VA-P1 picks the hub's spotter this is
    /// [`StubSpotter`], which never hits outside a test.
    spotter: Arc<dyn Spotter>,
    /// Where cut excerpts go (the arbiter, once it takes them).
    excerpts: Arc<dyn ExcerptSink>,
    /// The triggers each endpoint listens for.
    triggers: Arc<dyn TriggerSource>,
}

/// What the hub holds about a paired endpoint between requests.
#[derive(Debug, Default)]
pub struct LiveEndpoint {
    /// The latest beat and when it arrived.
    pub heartbeat: Option<(DateTime<Utc>, Heartbeat)>,
    pub ring: SegmentRing,
    /// The segment being watched for hits, and its excerpt so far.
    pub cutter: ExcerptCutter,
}

impl Default for VoiceEndpoints {
    fn default() -> Self {
        Self {
            pairings: Mutex::new(HashMap::new()),
            nonces: Mutex::new(NonceWindow::new(NONCES_PER_ENDPOINT)),
            config_dir: None,
            live: Arc::new(Mutex::new(HashMap::new())),
            forgotten: Mutex::new(VecDeque::new()),
            sweeper: OnceLock::new(),
            sweep_every: SWEEP_EVERY,
            spotter: Arc::new(StubSpotter::default()),
            excerpts: Arc::new(DiscardExcerpts::default()),
            triggers: Arc::new(NoTriggers),
        }
    }
}

impl VoiceEndpoints {
    /// A hub writing `voice-endpoints.toml` in `dir` (tests).
    pub fn with_config_dir(dir: PathBuf) -> Self {
        Self {
            config_dir: Some(dir),
            ..Self::default()
        }
    }

    /// The config file's path: the given directory, else the user's
    /// configuration directory (`AH_HOME`, or `~/.config/agent-harbor`).
    pub fn config_path(&self) -> Option<PathBuf> {
        self.config_dir
            .clone()
            .or_else(ah_core::ah_base_config_dir)
            .map(|d| d.join(CONFIG_FILE))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pairing>> {
        self.pairings.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Taken after [`Self::lock`] where both are held.
    fn nonces_lock(&self) -> std::sync::MutexGuard<'_, NonceWindow> {
        self.nonces.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Step 2: start a pairing for `request` from `source`. The caller has
    /// verified the request's signature, whose nonce is `signed_nonce`, and
    /// checked that the key is not already paired.
    ///
    /// The nonce is kept with the pairing and not in the nonce window: anybody
    /// can sign with a new key, and the pairings are bounded where the
    /// window's keys are not.
    pub fn start(
        &self,
        request: PairingRequest,
        signed_nonce: &str,
        source: IpAddr,
        now: DateTime<Utc>,
    ) -> Result<(Pairing, [u8; 32]), PairingRefusal> {
        let mut pairings = self.lock();
        pairings.retain(|_, p| !p.stale(now));
        // The window holds it when the key was paired then and is not now.
        if pairings.values().any(|p| p.started_by(&request.public_key, signed_nonce))
            || self.nonces_lock().holds(&b64(&request.public_key), signed_nonce)
        {
            return Err(PairingRefusal::Replayed);
        }
        if pairings.values().filter(|p| p.source == source && p.waiting(now)).count()
            >= MAX_WAITING_PER_SOURCE
        {
            return Err(PairingRefusal::TooManyWaiting);
        }
        if pairings.len() >= MAX_KEPT {
            return Err(PairingRefusal::HubFull);
        }
        let id = format!("pair-{}", uuid::Uuid::new_v4().simple());
        let hub_nonce = random_bytes::<32>();
        let code = pairing_code(
            &request.public_key,
            &request.endpoint_nonce,
            &hub_nonce,
            &id,
        );
        let pairing = Pairing {
            id: id.clone(),
            device_name: request.device_name,
            public_key: request.public_key,
            surface: request.surface,
            source,
            expires_at: now + PAIRING_LIFETIME,
            code,
            start_nonce: signed_nonce.to_string(),
            wrong_codes: 0,
            state: PairingState::Pending,
            endpoint_id: None,
            decided_at: None,
        };
        pairings.insert(id, pairing.clone());
        Ok((pairing, hub_nonce))
    }

    /// Step 2 from a key that is already paired: record the nonce of its
    /// verified request, signed at `at`, or refuse it as seen before.
    pub fn start_paired(
        &self,
        public_key: &[u8; 32],
        signed_nonce: &str,
        at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), RequestRefusal> {
        // It may be the request that started the pairing, sent again since.
        if self.lock().values().any(|p| p.started_by(public_key, signed_nonce)) {
            return Err(RequestRefusal::Replayed);
        }
        self.nonces_lock().check_and_record(&b64(public_key), signed_nonce, at, now)
    }

    /// The pairings waiting now, oldest expiry first.
    pub fn waiting(&self, now: DateTime<Utc>) -> Vec<Pairing> {
        let mut out: Vec<_> = self.lock().values().filter(|p| p.waiting(now)).cloned().collect();
        out.sort_by_key(|p| p.expires_at);
        out
    }

    /// A pairing, waiting or decided.
    pub fn get(&self, id: &str) -> Option<Pairing> {
        self.lock().get(id).cloned()
    }

    /// Step 4: check the typed code. On a match the pairing is returned for
    /// the caller to pin, then [`Self::mark_paired`]; a wrong code counts,
    /// and the third cancels it.
    pub fn check_code(
        &self,
        id: &str,
        typed: &str,
        now: DateTime<Utc>,
    ) -> Result<Pairing, PairingRefusal> {
        let mut pairings = self.lock();
        let p = pairings.get_mut(id).ok_or(PairingRefusal::Unknown)?;
        match p.state_at(now) {
            PairingState::Pending => {}
            PairingState::Cancelled => return Err(PairingRefusal::Gone),
            PairingState::Paired => return Err(PairingRefusal::AlreadyDecided),
        }
        if code_matches(&p.code, typed) {
            return Ok(p.clone());
        }
        p.wrong_codes += 1;
        let cancelled = p.wrong_codes >= MAX_WRONG_CODES;
        if cancelled {
            p.state = PairingState::Cancelled;
            p.decided_at = Some(now);
        }
        Err(PairingRefusal::WrongCode { cancelled })
    }

    /// Record that `id` was paired as `endpoint_id`.
    pub fn mark_paired(&self, id: &str, endpoint_id: &str, now: DateTime<Utc>) {
        if let Some(p) = self.lock().get_mut(id) {
            p.state = PairingState::Paired;
            p.endpoint_id = Some(endpoint_id.to_string());
            p.decided_at = Some(now);
        }
    }

    /// Cancel a waiting pairing.
    pub fn cancel(&self, id: &str, now: DateTime<Utc>) -> Result<(), PairingRefusal> {
        let mut pairings = self.lock();
        let p = pairings.get_mut(id).ok_or(PairingRefusal::Unknown)?;
        match p.state_at(now) {
            PairingState::Pending => {
                p.state = PairingState::Cancelled;
                p.decided_at = Some(now);
                Ok(())
            }
            PairingState::Cancelled => Err(PairingRefusal::Gone),
            PairingState::Paired => Err(PairingRefusal::AlreadyDecided),
        }
    }

    /// Step 6: verify a request signed by `key` as `signer` (an endpoint id,
    /// or a pairing id while the endpoint asks about its pairing), and record
    /// its nonce.
    pub fn verify_signed(
        &self,
        key: &ProvenanceVerifier,
        signer: &str,
        request: &SignedRequest<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), RequestRefusal> {
        if request.headers.endpoint != signer {
            return Err(RequestRefusal::BadSignature);
        }
        let at = ah_voice_endpoint::request::verify(
            key,
            request.headers,
            request.method,
            request.path_and_query,
            request.body,
            now,
        )?;
        self.nonces_lock().check_and_record(signer, &request.headers.nonce, at, now)
    }

    /// Forget an unpaired endpoint: its nonces, its beat and its ring. A
    /// request of it that was verified before and arrives after puts
    /// nothing back.
    pub fn forget(&self, endpoint_id: &str) {
        self.nonces_lock().forget(endpoint_id);
        let mut live = self.live_lock();
        if let Some(mut l) = live.remove(endpoint_id) {
            l.ring.clear();
        }
        let mut forgotten = self.forgotten_lock();
        if forgotten.len() >= FORGOTTEN_KEPT {
            forgotten.pop_front();
        }
        forgotten.push_back(endpoint_id.to_string());
    }

    fn live_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LiveEndpoint>> {
        self.live.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Taken after [`Self::live_lock`] where both are held.
    fn forgotten_lock(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        self.forgotten.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The endpoint's live state, unless it was just unpaired.
    fn live_entry<'a>(
        &self,
        live: &'a mut HashMap<String, LiveEndpoint>,
        endpoint_id: &str,
    ) -> Option<&'a mut LiveEndpoint> {
        if self.forgotten_lock().iter().any(|id| id == endpoint_id) {
            return None;
        }
        Some(live.entry(endpoint_id.to_string()).or_default())
    }

    /// Drop held audio by the hub's clock every [`SWEEP_EVERY`], on a thread
    /// of its own that ends once the hub's state is gone.
    fn start_sweeper(&self) {
        self.sweeper.get_or_init(|| {
            let live: Weak<Mutex<HashMap<String, LiveEndpoint>>> = Arc::downgrade(&self.live);
            let every = self.sweep_every;
            let started =
                std::thread::Builder::new().name("voice-ring-sweep".into()).spawn(move || {
                    loop {
                        std::thread::sleep(every);
                        let Some(live) = live.upgrade() else {
                            return;
                        };
                        let now = Utc::now();
                        for l in live.lock().unwrap_or_else(|p| p.into_inner()).values_mut() {
                            l.ring.expire(now);
                        }
                    }
                });
            if let Err(e) = started {
                tracing::warn!(
                    error = %e,
                    "could not start the voice ring sweeper; rings expire on their next chunk only"
                );
            }
        });
    }

    /// Sweep every `every` in place of [`SWEEP_EVERY`] (tests).
    pub fn with_sweep_every(mut self, every: std::time::Duration) -> Self {
        self.sweep_every = every;
        self
    }

    /// Record an endpoint's beat; `false` when the endpoint was just
    /// unpaired. A beat that says it is not listening clears its ring (the
    /// rolling buffer is cleared when listening stops).
    pub fn record_heartbeat(&self, endpoint_id: &str, beat: Heartbeat, now: DateTime<Utc>) -> bool {
        let mut live = self.live_lock();
        let Some(entry) = self.live_entry(&mut live, endpoint_id) else {
            return false;
        };
        if beat.listening == ListeningState::Off {
            entry.ring.clear();
            entry.cutter.clear();
        }
        entry.heartbeat = Some((now, beat));
        true
    }

    /// Add a VAD-forward chunk, received at `now`, to the endpoint's ring;
    /// `Ok(false)` drops it, because the endpoint was just unpaired.
    pub fn push_chunk(
        &self,
        endpoint_id: &str,
        place: &ChunkPlace,
        samples: Vec<i16>,
        triggers: &[ListenTrigger],
        now: DateTime<Utc>,
    ) -> Result<bool, RingRefusal> {
        self.start_sweeper();
        let mut live = self.live_lock();
        let Some(l) = self.live_entry(&mut live, endpoint_id) else {
            return Ok(false);
        };
        let clears = l.ring.clears();
        let chunk = l.ring.push(place, samples, now)?;
        if l.ring.clears() != clears {
            // The endpoint's clock went back: the watched segment's times no
            // longer apply.
            l.cutter.clear();
        }
        // The stub's scan is a lookup. A real spotter (VA-P1) moves off the
        // request path, onto a worker fed from the ring.
        let hits = self.spotter.scan(endpoint_id, &chunk, triggers);
        let excerpts = l.cutter.on_chunk(endpoint_id, &l.ring, &chunk, hits, &|h| {
            context_of(triggers, h)
        });
        drop(live);
        for e in excerpts {
            self.excerpts.excerpt(e);
        }
        Ok(true)
    }

    /// Replace the trigger source (tests, and the runtime handler when it
    /// lands).
    pub fn with_triggers(mut self, triggers: Arc<dyn TriggerSource>) -> Self {
        self.triggers = triggers;
        self
    }

    /// The endpoint's config answer: its entry, the triggers it listens for,
    /// and the `configVersion` covering both.
    pub fn answer(&self, device_name: &str, entry: EndpointEntry) -> ConfigAnswer {
        let triggers = self.triggers.triggers_for(device_name, &entry);
        ConfigAnswer::new(entry, triggers)
    }

    /// Replace the spotter and the excerpt sink (tests, and the arbiter when
    /// it lands).
    pub fn with_spotter(
        mut self,
        spotter: Arc<dyn Spotter>,
        excerpts: Arc<dyn ExcerptSink>,
    ) -> Self {
        self.spotter = spotter;
        self.excerpts = excerpts;
        self
    }

    /// Clear an endpoint's ring (its entry no longer says `vad-forward`).
    pub fn clear_ring(&self, endpoint_id: &str) {
        if let Some(live) = self.live_lock().get_mut(endpoint_id) {
            live.ring.clear();
            live.cutter.clear();
        }
    }

    /// The registry's view of an endpoint's live state: its latest beat (with
    /// the time it arrived), its notes, and its ring's size, never its audio.
    pub fn live_json(&self, endpoint_id: &str) -> serde_json::Value {
        let live = self.live_lock();
        let Some(l) = live.get(endpoint_id) else {
            return serde_json::json!({
                "heartbeat": null, "notes": [], "ring": { "segments": 0, "heldMs": 0 },
                "spotter": self.spotter.id(),
            });
        };
        let heartbeat = l.heartbeat.as_ref().map(|(at, beat)| {
            let mut v = serde_json::to_value(beat).unwrap_or(serde_json::Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.remove("notes");
                o.insert(
                    "receivedAt".into(),
                    serde_json::Value::String(
                        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    ),
                );
            }
            v
        });
        let notes = l.heartbeat.as_ref().map(|(_, b)| b.notes.clone()).unwrap_or_default();
        serde_json::json!({
            "heartbeat": heartbeat,
            "notes": notes,
            "ring": { "segments": l.ring.segments(), "heldMs": l.ring.held_ms() },
            "spotter": self.spotter.id(),
        })
    }

    /// Run `f` over an endpoint's ring (the spotter's and the excerpt's
    /// read).
    pub fn with_ring<T>(&self, endpoint_id: &str, f: impl FnOnce(&SegmentRing) -> T) -> Option<T> {
        self.live_lock().get(endpoint_id).map(|l| f(&l.ring))
    }
}

/// `device_name`'s entry in the `voice-endpoints.toml` at `path`, parsed
/// strictly (unknown keys are refused); an absent file or entry is the empty
/// entry, every key at its default.
pub fn read_endpoint_entry(path: &Path, device_name: &str) -> Result<EndpointEntry, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(ConfigError(format!("{}: {e}", path.display()))),
    };
    Ok(VoiceEndpointsFile::parse(&text)?.entry(device_name))
}

/// Write `device_name`'s entry in `voice-endpoints.toml` at `path` with its
/// room, and add the room to `[rooms].names`; every other key, comment and
/// entry in the file is kept as it was. The file is replaced atomically.
pub fn write_endpoint_entry(path: &Path, device_name: &str, room: &str) -> std::io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut doc: toml_edit::Document = text.parse().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{}: {e}", path.display()),
        )
    })?;
    let invalid = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{}: {what}", path.display()),
        )
    };

    let rooms = doc
        .entry("rooms")
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or_else(|| invalid("[rooms] is not a table"))?;
    let names = rooms
        .entry("names")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| invalid("[rooms].names is not an array"))?;
    if !names.iter().any(|n| n.as_str() == Some(room)) {
        names.push(room);
    }

    let endpoints = doc.entry("endpoints").or_insert(toml_edit::table());
    let endpoints =
        endpoints.as_table_mut().ok_or_else(|| invalid("[endpoints] is not a table"))?;
    endpoints.set_implicit(true);
    let entry = endpoints
        .entry(device_name)
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or_else(|| invalid("the endpoint's entry is not a table"))?;
    entry["room"] = toml_edit::value(room);

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string())?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vault_crypto::sign::ProvenanceSigner;
    use ah_voice_endpoint::wire::StartPairing;
    use std::net::Ipv4Addr;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-12T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    fn request(signer: &ProvenanceSigner, name: &str) -> PairingRequest {
        PairingRequest::parse(&StartPairing {
            device_name: name.into(),
            public_key: b64(&signer.verifying_key().to_bytes()),
            surface: serde_json::json!({"mic": true, "speaker": true, "screen": "none"}),
            nonce: b64(&[5u8; 32]),
        })
        .unwrap()
    }

    #[derive(Debug, Default)]
    struct KeptExcerpts(Mutex<Vec<crate::voice_spotter::Excerpt>>);
    impl ExcerptSink for KeptExcerpts {
        fn excerpt(&self, e: crate::voice_spotter::Excerpt) {
            self.0.lock().unwrap().push(e);
        }
    }

    #[test]
    fn a_hit_in_a_forwarded_segment_reaches_the_sink_and_nothing_else_does() {
        let stub = Arc::new(StubSpotter::default());
        let sink = Arc::new(KeptExcerpts::default());
        let hub = VoiceEndpoints::default().with_spotter(stub.clone(), sink.clone());
        let listed = [ListenTrigger::new("app-a/0", "wake", None)];
        assert!(hub.live_json("ep-1")["spotter"].as_str().unwrap().starts_with("stub"));
        let place = |segment, chunk, secs: i64, last| ChunkPlace {
            segment,
            chunk,
            start: now() + Duration::seconds(secs),
            last,
        };
        // The hub's clock: a second after each chunk starts.
        let at = |secs: i64| now() + Duration::seconds(secs);
        // Segment 0, no hit: nothing leaves the ring.
        hub.push_chunk(
            "ep-1",
            &place(0, 0, 0, true),
            vec![1; 16_000],
            &listed,
            at(1),
        )
        .unwrap();
        // Segment 1, a scripted hit at 3.5 s: one excerpt, the whole segment.
        stub.script(
            "ep-1",
            crate::voice_spotter::Hit {
                trigger: "app-a/0".into(),
                at: now() + Duration::milliseconds(3_500),
                score: 0.8,
            },
        );
        hub.push_chunk(
            "ep-1",
            &place(1, 0, 3, false),
            vec![2; 16_000],
            &listed,
            at(4),
        )
        .unwrap();
        assert!(
            sink.0.lock().unwrap().is_empty(),
            "the segment is still open"
        );
        hub.push_chunk(
            "ep-1",
            &place(1, 1, 4, true),
            vec![3; 8_000],
            &listed,
            at(5),
        )
        .unwrap();
        let kept = sink.0.lock().unwrap().clone();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].start, now() + Duration::seconds(3));
        assert_eq!(kept[0].samples.len(), 24_000);
        assert!(kept[0].samples.iter().all(|&v| v == 2 || v == 3));
        assert_eq!(kept[0].hits.len(), 1);
        // Another endpoint's script never hits ep-2, and a beat saying "off"
        // forgets ep-1's open segment along with its ring.
        hub.push_chunk(
            "ep-2",
            &place(0, 0, 3, true),
            vec![4; 16_000],
            &listed,
            at(4),
        )
        .unwrap();
        stub.script(
            "ep-1",
            crate::voice_spotter::Hit {
                trigger: "app-a/0".into(),
                at: now() + Duration::milliseconds(10_500),
                score: 0.8,
            },
        );
        hub.push_chunk(
            "ep-1",
            &place(2, 0, 10, false),
            vec![5; 16_000],
            &listed,
            at(11),
        )
        .unwrap();
        hub.record_heartbeat("ep-1", Heartbeat::new(60, ListeningState::Off, 0), now());
        hub.push_chunk(
            "ep-1",
            &place(3, 0, 20, true),
            vec![6; 16_000],
            &listed,
            at(21),
        )
        .unwrap();
        assert_eq!(sink.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_request_is_checked() {
        let k = ProvenanceSigner::generate();
        let r = request(&k, " kitchen-board ");
        assert_eq!(r.device_name, "kitchen-board");
        assert_eq!(r.surface.kind, Some(SurfaceKind::Endpoint));
        let bad = |f: &dyn Fn(&mut StartPairing)| {
            let mut b = StartPairing {
                device_name: "x".into(),
                public_key: b64(&k.verifying_key().to_bytes()),
                surface: serde_json::json!({}),
                nonce: b64(&[5u8; 32]),
            };
            f(&mut b);
            PairingRequest::parse(&b).unwrap_err()
        };
        assert!(matches!(
            bad(&|b| b.device_name = String::new()),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.device_name = "a\"b".into()),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.device_name = "n".repeat(65)),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.public_key = b64(&[1u8; 31])),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.nonce = "short".into()),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.surface = serde_json::json!({"kind": "browser"})),
            PairingRefusal::Invalid(_)
        ));
        assert!(matches!(
            bad(&|b| b.surface = serde_json::json!({"screen": "huge"})),
            PairingRefusal::Invalid(_)
        ));
    }

    #[test]
    fn the_code_pairs_and_wrong_codes_cancel_on_the_third() {
        let hub = VoiceEndpoints::default();
        let k = ProvenanceSigner::generate();
        let r = request(&k, "board");
        let (p, hub_nonce) = hub.start(r.clone(), "n", ip(1), now()).unwrap();
        // The endpoint derives the same code from what it sent and was told.
        let code = pairing_code(&r.public_key, &r.endpoint_nonce, &hub_nonce, &p.id);
        let wrong = if code == "000000" { "000001" } else { "000000" };
        assert_eq!(
            hub.check_code(&p.id, wrong, now()),
            Err(PairingRefusal::WrongCode { cancelled: false })
        );
        assert_eq!(
            hub.check_code(&p.id, wrong, now()),
            Err(PairingRefusal::WrongCode { cancelled: false })
        );
        assert_eq!(hub.check_code(&p.id, &code, now()).unwrap().id, p.id);
        hub.mark_paired(&p.id, "ep-1", now());
        assert_eq!(hub.get(&p.id).unwrap().state, PairingState::Paired);
        assert_eq!(
            hub.check_code(&p.id, &code, now()),
            Err(PairingRefusal::AlreadyDecided)
        );

        let (q, _) = hub
            .start(
                request(&ProvenanceSigner::generate(), "b2"),
                "n",
                ip(1),
                now(),
            )
            .unwrap();
        for cancelled in [false, false, true] {
            assert_eq!(
                hub.check_code(&q.id, "x", now()),
                Err(PairingRefusal::WrongCode { cancelled })
            );
        }
        assert_eq!(hub.get(&q.id).unwrap().state, PairingState::Cancelled);
        assert_eq!(hub.check_code(&q.id, "x", now()), Err(PairingRefusal::Gone));
        assert_eq!(
            hub.check_code("pair-none", "x", now()),
            Err(PairingRefusal::Unknown)
        );
    }

    #[test]
    fn a_pairing_expires_after_five_minutes() {
        let hub = VoiceEndpoints::default();
        let (p, _) = hub
            .start(
                request(&ProvenanceSigner::generate(), "b"),
                "n",
                ip(1),
                now(),
            )
            .unwrap();
        let later = now() + Duration::minutes(5);
        assert_eq!(
            hub.get(&p.id).unwrap().state_at(later - Duration::seconds(1)),
            PairingState::Pending
        );
        assert_eq!(
            hub.get(&p.id).unwrap().state_at(later),
            PairingState::Cancelled
        );
        assert_eq!(
            hub.check_code(&p.id, "123456", later),
            Err(PairingRefusal::Gone)
        );
        assert!(hub.waiting(later).is_empty());
    }

    #[test]
    fn five_wait_per_source_address() {
        let hub = VoiceEndpoints::default();
        for _ in 0..MAX_WAITING_PER_SOURCE {
            hub.start(
                request(&ProvenanceSigner::generate(), "b"),
                "n",
                ip(1),
                now(),
            )
            .unwrap();
        }
        assert_eq!(
            hub.start(
                request(&ProvenanceSigner::generate(), "b"),
                "n",
                ip(1),
                now()
            )
            .unwrap_err(),
            PairingRefusal::TooManyWaiting
        );
        // Another address is not held back.
        hub.start(
            request(&ProvenanceSigner::generate(), "b"),
            "n",
            ip(2),
            now(),
        )
        .unwrap();
        assert_eq!(hub.waiting(now()).len(), MAX_WAITING_PER_SOURCE + 1);
        // Once the first five expired, the address may start pairing again;
        // only that new pairing is waiting then.
        let later = now() + Duration::minutes(6);
        hub.start(
            request(&ProvenanceSigner::generate(), "b"),
            "n",
            ip(1),
            later,
        )
        .unwrap();
        assert_eq!(hub.waiting(later).len(), 1);
    }

    #[test]
    fn cancel_only_a_waiting_pairing() {
        let hub = VoiceEndpoints::default();
        let (p, _) = hub
            .start(
                request(&ProvenanceSigner::generate(), "b"),
                "n",
                ip(1),
                now(),
            )
            .unwrap();
        hub.cancel(&p.id, now()).unwrap();
        assert_eq!(hub.cancel(&p.id, now()), Err(PairingRefusal::Gone));
        assert_eq!(hub.cancel("pair-none", now()), Err(PairingRefusal::Unknown));
    }

    #[test]
    fn a_signed_request_is_verified_once_and_bound_to_its_signer() {
        let hub = VoiceEndpoints::default();
        let k = ProvenanceSigner::generate();
        let h = ah_voice_endpoint::request::sign(&k, "pair-1", "GET", "/p", b"", now());
        let v = k.verifying_key();
        let r = SignedRequest {
            headers: &h,
            method: "GET",
            path_and_query: "/p",
            body: b"",
        };
        assert_eq!(
            hub.verify_signed(&v, "pair-2", &r, now()),
            Err(RequestRefusal::BadSignature)
        );
        assert_eq!(hub.verify_signed(&v, "pair-1", &r, now()), Ok(()));
        assert_eq!(
            hub.verify_signed(&v, "pair-1", &r, now()),
            Err(RequestRefusal::Replayed)
        );
    }

    #[test]
    fn the_config_entry_keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        std::fs::write(
            &path,
            "# my home\n[rooms]\nnames = [\"office\"]\n\n[endpoints.\"kitchen-board\"]\nroom = \"office\"\necho_cancel = \"none\" # measured\n",
        )
        .unwrap();
        write_endpoint_entry(&path, "kitchen-board", "kitchen").unwrap();
        write_endpoint_entry(&path, "bedroom phone", "bedroom").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my home"));
        assert!(text.contains("echo_cancel = \"none\" # measured"));
        let doc: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(doc["rooms"]["names"].as_array().unwrap().len(), 3);
        assert_eq!(
            doc["endpoints"]["kitchen-board"]["room"].as_str(),
            Some("kitchen")
        );
        assert_eq!(
            doc["endpoints"]["bedroom phone"]["room"].as_str(),
            Some("bedroom")
        );
        // A new file is made when there is none.
        let fresh = dir.path().join("sub").join(CONFIG_FILE);
        write_endpoint_entry(&fresh, "b", "hall").unwrap();
        assert!(std::fs::read_to_string(&fresh).unwrap().contains("hall"));
    }

    /// A chunk of `secs` of audio whose last sample reached the hub at
    /// `received`.
    fn chunk_at(segment: u64, received: DateTime<Utc>, secs: i64) -> (ChunkPlace, Vec<i16>) {
        (
            ChunkPlace {
                segment,
                chunk: 0,
                start: received - Duration::seconds(secs),
                last: true,
            },
            vec![1; secs as usize * 16_000],
        )
    }

    #[test]
    fn a_silent_endpoints_audio_is_dropped_by_the_hubs_clock() {
        let hub = VoiceEndpoints::default().with_sweep_every(std::time::Duration::from_millis(10));
        let held = |id: &str| hub.with_ring(id, |r| r.samples()).unwrap_or(0);
        // ep-1's chunk arrived 25 s ago and nothing came after it, so its
        // audio is 30 s old within 5 s from now; ep-2's arrives now.
        let (p, s) = chunk_at(0, Utc::now() - Duration::seconds(25), 1);
        assert!(hub.push_chunk("ep-1", &p, s, &[], p.start + Duration::seconds(1)).unwrap());
        let (p, s) = chunk_at(0, Utc::now(), 1);
        assert!(hub.push_chunk("ep-2", &p, s, &[], Utc::now()).unwrap());
        assert_eq!(held("ep-1"), 16_000, "nothing is dropped as it arrives");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while held("ep-1") > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "ep-1 still holds {} samples",
                held("ep-1")
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Negative control: the audio that arrived now is held.
        assert_eq!(held("ep-2"), 16_000);
        assert_eq!(hub.live_json("ep-1")["ring"]["heldMs"], 0);
    }

    #[test]
    fn an_unpaired_endpoints_late_requests_put_nothing_back() {
        let hub = VoiceEndpoints::default();
        let (p, s) = chunk_at(0, now(), 1);
        assert!(hub.push_chunk("ep-1", &p, s, &[], now()).unwrap());
        hub.forget("ep-1");
        // Verified before the unpairing, arriving after it.
        let (p, s) = chunk_at(1, now() + Duration::seconds(2), 1);
        assert!(!hub.push_chunk("ep-1", &p, s, &[], now() + Duration::seconds(2)).unwrap());
        assert!(!hub.record_heartbeat("ep-1", Heartbeat::new(60, ListeningState::On, 0), now()));
        assert!(hub.with_ring("ep-1", |r| r.samples()).is_none());
        assert_eq!(hub.live_json("ep-1")["heartbeat"], serde_json::Value::Null);
        // Negative control: another endpoint's chunk is kept.
        let (p, s) = chunk_at(0, now(), 1);
        assert!(hub.push_chunk("ep-2", &p, s, &[], now()).unwrap());
        assert_eq!(hub.with_ring("ep-2", |r| r.samples()), Some(16_000));
    }

    #[test]
    fn a_clock_going_back_drops_the_excerpt_being_watched() {
        let stub = Arc::new(StubSpotter::default());
        let sink = Arc::new(KeptExcerpts::default());
        let hub = VoiceEndpoints::default().with_spotter(stub.clone(), sink.clone());
        let listed = [ListenTrigger::new("app-a/0", "wake", None)];
        let hit = crate::voice_spotter::Hit {
            trigger: "app-a/0".into(),
            at: now() + Duration::milliseconds(3_500),
            score: 0.8,
        };
        let place = |segment, secs: i64, last| ChunkPlace {
            segment,
            chunk: 0,
            start: now() + Duration::seconds(secs),
            last,
        };
        for id in ["ep-1", "ep-2"] {
            stub.script(id, hit.clone());
            hub.push_chunk(id, &place(1, 3, false), vec![2; 16_000], &listed, now())
                .unwrap();
        }
        // ep-2 goes on: its watched segment is cut, with its audio.
        hub.push_chunk("ep-2", &place(2, 5, true), vec![3; 16_000], &listed, now())
            .unwrap();
        // ep-1 restarts with its clock a minute back: what it was watching
        // has no audio left to cut.
        hub.push_chunk(
            "ep-1",
            &place(0, -57, true),
            vec![4; 16_000],
            &listed,
            now(),
        )
        .unwrap();
        let kept = sink.0.lock().unwrap().clone();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(kept[0].endpoint_id, "ep-2");
        assert_eq!(kept[0].samples.len(), 16_000);
        assert_eq!(hub.with_ring("ep-1", |r| r.samples()), Some(16_000));
    }
}
