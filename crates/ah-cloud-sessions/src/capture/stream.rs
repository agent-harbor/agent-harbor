// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The streaming capture interface beside `CloudService`
//! (`specs/Cloud-Session-Event-Capture.md` § Single Observer & Attach
//! Registry) and `CloudEventCapture`, the tier-fallback loop over it
//! (§ Transport Tier Hierarchy & Fallback, CACP-AREQ3, CACP-AREQ4,
//! CACP-D4).
//!
//! A provider implements [`CloudCaptureDriver`]: it names the tiers it can
//! capture on, highest fidelity first, and opens a [`CloudEventStream`] on
//! one of them. [`CloudEventCapture`] opens the best tier and, when a tier
//! fails, emits an explicit `FidelityDegraded` event naming the failing tier,
//! the cause and the fallback tier, then continues on the fallback. It never
//! swallows a transport failure and never invents an event in its place.

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;

use super::events::{CaptureTransportTier, CapturedCloudEvent, CapturedPayload, DegradeCause};
use super::target::{CaptureCursor, CaptureTarget};
use crate::service::ServiceId;

/// What went wrong with a capture tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureErrorKind {
    /// The login expired (HTTP 401/403, a signed-out page).
    AuthExpired,
    /// The page or frame schema no longer matches the adapter.
    SelectorDrift,
    /// The provider throttled the capture.
    RateLimited,
    /// The endpoint is unreachable or failing.
    EndpointUnavailable,
    /// The remote session does not exist. Not a tier failure: no lower tier
    /// can find it either, so capture stops.
    NotFound,
    /// The driver cannot capture on the requested tier at all.
    Unsupported,
    /// Anything else.
    Other,
}

impl CaptureErrorKind {
    /// The degrade cause this failure reports, or `None` when it ends the
    /// capture instead of degrading it.
    pub const fn degrade_cause(self) -> Option<DegradeCause> {
        match self {
            Self::AuthExpired => Some(DegradeCause::AuthExpired),
            Self::SelectorDrift => Some(DegradeCause::SelectorDrift),
            Self::RateLimited => Some(DegradeCause::RateLimited),
            Self::EndpointUnavailable => Some(DegradeCause::EndpointUnavailable),
            Self::Unsupported | Self::Other => Some(DegradeCause::Other),
            Self::NotFound => None,
        }
    }
}

/// A capture tier's failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct CaptureError {
    pub kind: CaptureErrorKind,
    pub message: String,
}

impl CaptureError {
    pub fn new(kind: CaptureErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// One open capture of one remote session on one tier.
#[async_trait]
pub trait CloudEventStream: Send {
    /// The tier this stream captures on.
    fn tier(&self) -> CaptureTransportTier;

    /// The next captured event, in provider order. `Ok(None)` when the
    /// remote session ended and nothing more will come; `Err` when this tier
    /// failed (the caller decides whether to fall back).
    async fn next_event(&mut self) -> Result<Option<CapturedCloudEvent>, CaptureError>;
}

/// A provider's capture adapter.
#[async_trait]
pub trait CloudCaptureDriver: Send + Sync {
    /// The provider it captures.
    fn service(&self) -> ServiceId;

    /// The tiers it can capture on, highest fidelity first. Never empty.
    fn tiers(&self) -> Vec<CaptureTransportTier>;

    /// Opens a capture of `target` on `tier`, resuming after `cursor`. An
    /// attached target replays the history after `cursor` first, then
    /// follows the session live.
    async fn open(
        &self,
        target: &CaptureTarget,
        tier: CaptureTransportTier,
        cursor: &CaptureCursor,
    ) -> Result<Box<dyn CloudEventStream>, CaptureError>;
}

/// What [`CloudEventCapture::next`] yields.
#[derive(Debug)]
pub enum CaptureItem {
    /// A captured (or capture-synthesized `FidelityDegraded`) event.
    Event(CapturedCloudEvent),
    /// Capture ended: the remote session finished (`None`) or capture cannot
    /// continue on any tier (`Some`, after the last `FidelityDegraded`).
    End(Option<CaptureError>),
}

/// The tier-fallback loop over one driver and one target.
pub struct CloudEventCapture {
    driver: Arc<dyn CloudCaptureDriver>,
    target: CaptureTarget,
    tiers: Vec<CaptureTransportTier>,
    /// Index into `tiers` of the tier in use (or to open next).
    tier_index: usize,
    stream: Option<Box<dyn CloudEventStream>>,
    pending: VecDeque<CapturedCloudEvent>,
    /// Updated as events pass, so a tier opened after a fallback resumes
    /// where the failed one stopped.
    cursor: CaptureCursor,
    /// Synthesized events so far, part of their ids.
    synthesized: u64,
    clock: fn() -> u64,
    ended: bool,
    /// Why capture could not continue, reported once by the `End` that
    /// follows the last queued event.
    final_error: Option<CaptureError>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl CloudEventCapture {
    /// A capture of `target` through `driver`, starting after `cursor` on the
    /// driver's highest tier.
    pub fn new(
        driver: Arc<dyn CloudCaptureDriver>,
        target: CaptureTarget,
        cursor: CaptureCursor,
    ) -> Self {
        let mut tiers = driver.tiers();
        tiers.sort();
        tiers.dedup();
        Self {
            driver,
            target,
            tiers,
            tier_index: 0,
            stream: None,
            pending: VecDeque::new(),
            cursor,
            synthesized: 0,
            clock: now_ms,
            ended: false,
            final_error: None,
        }
    }

    /// The tier capture is on now (or will open next).
    pub fn current_tier(&self) -> Option<CaptureTransportTier> {
        self.tiers.get(self.tier_index).copied()
    }

    /// The next item. After [`CaptureItem::End`] every call yields
    /// `End(None)`.
    ///
    /// Cancel-safe only between items: dropping the future while a tier is
    /// being opened loses nothing (the open is retried), but dropping it
    /// while a stream is mid-read is up to that stream.
    pub async fn next(&mut self) -> CaptureItem {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return CaptureItem::Event(event);
            }
            if self.ended {
                return CaptureItem::End(self.final_error.take());
            }
            let Some(tier) = self.current_tier() else {
                self.ended = true;
                return CaptureItem::End(Some(CaptureError::new(
                    CaptureErrorKind::Unsupported,
                    format!("{} offers no capture tier", self.target.service),
                )));
            };
            if self.stream.is_none() {
                match self.driver.open(&self.target, tier, &self.cursor).await {
                    Ok(stream) => self.stream = Some(stream),
                    Err(error) => {
                        if let Some(end) = self.degrade(tier, error) {
                            return end;
                        }
                        continue;
                    }
                }
            }
            let Some(stream) = self.stream.as_mut() else {
                continue;
            };
            match stream.next_event().await {
                Ok(Some(event)) => {
                    self.cursor.high_water_seq =
                        Some(self.cursor.high_water_seq.map_or(event.seq, |hw| hw.max(event.seq)));
                    return CaptureItem::Event(event);
                }
                Ok(None) => {
                    self.ended = true;
                    self.stream = None;
                    return CaptureItem::End(None);
                }
                Err(error) => {
                    self.stream = None;
                    if let Some(end) = self.degrade(tier, error) {
                        return end;
                    }
                }
            }
        }
    }

    /// Step down from `failed` after `error`: queue the explicit
    /// `FidelityDegraded` event and move to the next tier. Returns the end
    /// item when capture cannot continue.
    fn degrade(
        &mut self,
        failed: CaptureTransportTier,
        error: CaptureError,
    ) -> Option<CaptureItem> {
        let Some(cause) = error.kind.degrade_cause() else {
            self.ended = true;
            return Some(CaptureItem::End(Some(error)));
        };
        self.tier_index += 1;
        let to = self.current_tier();
        self.synthesized += 1;
        let timestamp_ms = (self.clock)();
        let payload = CapturedPayload::FidelityDegraded {
            from: failed,
            to,
            cause,
            detail: error.message.clone(),
        };
        self.pending.push_back(CapturedCloudEvent {
            service: self.target.service,
            external_session_id: self.target.external_session_id.clone(),
            // Capture-synthesized: unique per occurrence, so a degradation
            // in a later capture run is recorded again rather than deduped
            // against an earlier one.
            provider_event_id: format!(
                "ah-capture:fidelity_degraded:{}:{}:{}:{timestamp_ms}:{}",
                failed.as_str(),
                to.map(CaptureTransportTier::as_str).unwrap_or("none"),
                cause.as_str(),
                self.synthesized
            ),
            seq: self.cursor.high_water_seq.unwrap_or(0),
            timestamp_ms,
            transport_tier: failed,
            payload,
        });
        if to.is_none() {
            // The degraded event is still delivered first (it is pending),
            // then the end with its cause.
            self.ended = true;
            self.final_error = Some(error);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A stream that plays a script: events, then an error or the end.
    struct Scripted {
        tier: CaptureTransportTier,
        items: VecDeque<Result<Option<CapturedCloudEvent>, CaptureError>>,
    }

    #[async_trait]
    impl CloudEventStream for Scripted {
        fn tier(&self) -> CaptureTransportTier {
            self.tier
        }
        async fn next_event(&mut self) -> Result<Option<CapturedCloudEvent>, CaptureError> {
            self.items.pop_front().unwrap_or(Ok(None))
        }
    }

    struct Driver {
        scripts: Mutex<Vec<(CaptureTransportTier, Scripted)>>,
        opened: Mutex<Vec<CaptureTransportTier>>,
    }

    #[async_trait]
    impl CloudCaptureDriver for Driver {
        fn service(&self) -> ServiceId {
            ServiceId::Cursor
        }
        fn tiers(&self) -> Vec<CaptureTransportTier> {
            vec![
                CaptureTransportTier::CoarsePoll,
                CaptureTransportTier::BrowserCdp,
            ]
        }
        async fn open(
            &self,
            _target: &CaptureTarget,
            tier: CaptureTransportTier,
            _cursor: &CaptureCursor,
        ) -> Result<Box<dyn CloudEventStream>, CaptureError> {
            self.opened.lock().unwrap().push(tier);
            let mut scripts = self.scripts.lock().unwrap();
            let index = scripts.iter().position(|(t, _)| *t == tier).ok_or_else(|| {
                CaptureError::new(CaptureErrorKind::EndpointUnavailable, "no script")
            })?;
            Ok(Box::new(scripts.remove(index).1))
        }
    }

    fn event(seq: u64, tier: CaptureTransportTier) -> CapturedCloudEvent {
        CapturedCloudEvent {
            service: ServiceId::Cursor,
            external_session_id: "bc-1".into(),
            provider_event_id: format!("e{seq}"),
            seq,
            timestamp_ms: 1,
            transport_tier: tier,
            payload: CapturedPayload::Thought { text: "t".into() },
        }
    }

    #[tokio::test]
    async fn a_failing_tier_degrades_explicitly_to_the_next() {
        use CaptureTransportTier::{BrowserCdp, CoarsePoll};
        let driver = Arc::new(Driver {
            scripts: Mutex::new(vec![
                (
                    BrowserCdp,
                    Scripted {
                        tier: BrowserCdp,
                        items: VecDeque::from([
                            Ok(Some(event(1, BrowserCdp))),
                            Err(CaptureError::new(CaptureErrorKind::SelectorDrift, "drift")),
                        ]),
                    },
                ),
                (
                    CoarsePoll,
                    Scripted {
                        tier: CoarsePoll,
                        items: VecDeque::from([Ok(Some(event(2, CoarsePoll)))]),
                    },
                ),
            ]),
            opened: Mutex::new(Vec::new()),
        });
        let mut capture = CloudEventCapture::new(
            driver.clone(),
            CaptureTarget::launched(ServiceId::Cursor, "bc-1"),
            CaptureCursor::default(),
        );
        let mut kinds = Vec::new();
        loop {
            match capture.next().await {
                CaptureItem::Event(e) => kinds.push((e.payload.kind(), e.transport_tier)),
                CaptureItem::End(error) => {
                    assert!(error.is_none(), "{error:?}");
                    break;
                }
            }
        }
        assert_eq!(
            kinds,
            vec![
                ("thought", BrowserCdp),
                ("fidelity_degraded", BrowserCdp),
                ("thought", CoarsePoll),
            ]
        );
        // Highest fidelity first, whatever order the driver listed.
        assert_eq!(*driver.opened.lock().unwrap(), vec![BrowserCdp, CoarsePoll]);
    }

    #[tokio::test]
    async fn the_last_tier_failing_reports_then_ends_with_the_cause() {
        use CaptureTransportTier::BrowserCdp;
        let driver = Arc::new(Driver {
            scripts: Mutex::new(vec![(
                BrowserCdp,
                Scripted {
                    tier: BrowserCdp,
                    items: VecDeque::from([Err(CaptureError::new(
                        CaptureErrorKind::AuthExpired,
                        "401",
                    ))]),
                },
            )]),
            opened: Mutex::new(Vec::new()),
        });
        let mut capture = CloudEventCapture::new(
            driver,
            CaptureTarget::launched(ServiceId::Cursor, "bc-1"),
            CaptureCursor::default(),
        );
        // BrowserCdp fails with auth; CoarsePoll has no script and fails to
        // open, so two degradations, the last with no fallback.
        let CaptureItem::Event(first) = capture.next().await else {
            panic!("event")
        };
        assert!(matches!(
            first.payload,
            CapturedPayload::FidelityDegraded {
                cause: DegradeCause::AuthExpired,
                to: Some(CaptureTransportTier::CoarsePoll),
                ..
            }
        ));
        let CaptureItem::Event(second) = capture.next().await else {
            panic!("event")
        };
        assert!(matches!(
            second.payload,
            CapturedPayload::FidelityDegraded { to: None, .. }
        ));
        assert!(matches!(capture.next().await, CaptureItem::End(Some(_))));
        assert!(matches!(capture.next().await, CaptureItem::End(None)));
    }
}
