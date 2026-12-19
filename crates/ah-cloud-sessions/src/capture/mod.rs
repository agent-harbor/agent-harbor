// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud session event capture (`specs/Cloud-Session-Event-Capture.md`,
//! CACP-AREQ1..6): the streaming interface beside `CloudService` that turns a
//! remote session's activity into the canonical `SessionEvent` stream.
//!
//! * [`events`]: [`CapturedCloudEvent`], its payloads and the transport
//!   tiers;
//! * [`target`]: [`AttachSpec`] (attach by id or URL), [`CaptureTarget`] and
//!   the resume [`CaptureCursor`];
//! * [`stream`]: the [`CloudEventStream`] / [`CloudCaptureDriver`] traits and
//!   [`CloudEventCapture`], the explicit tier-fallback loop;
//! * [`scrub`]: the credential filter every event passes before
//!   normalization;
//! * [`normalize`]: [`CloudEventNormalizer`], captured events into
//!   `ah_rest_api_contract::SessionEvent` without touching the SSZ union.
//!
//! The daemon side (one observer per remote session, the cursor file,
//! persistence into `events.ahr` and SSE fan-out) is
//! `ah_rest_server::cloud_capture`.

pub mod events;
pub mod normalize;
pub mod scrub;
pub mod stream;
pub mod target;

pub use events::{
    CaptureTransportTier, CapturedCloudEvent, CapturedPayload, CapturedPlanEntry,
    CapturedPullRequestState, CloudActivityStatus, DedupKey, DegradeCause, RateLimitPhase,
    synthesized_event_id,
};
pub use normalize::CloudEventNormalizer;
pub use scrub::{ScrubError, scrub_event};
pub use stream::{
    CaptureError, CaptureErrorKind, CaptureItem, CloudCaptureDriver, CloudEventCapture,
    CloudEventStream,
};
pub use target::{AttachSpec, AttachSpecError, CaptureCursor, CaptureOrigin, CaptureTarget};
