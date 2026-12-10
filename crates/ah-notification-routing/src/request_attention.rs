// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-side bridge for the JS `ah.requestHumanAttention(opts)` API.
//!
//! This module implements **Milestone M11** of the AH-Browser primitives:
//! the Rust function the Electron host's JS binding invokes (via IPC)
//! when an automation script (`ah browser`, `ah desktop`, AMPA
//! UI-automation adapter) needs to escalate to a human (2FA, CAPTCHA,
//! expired login, ambiguous UI state, etc.).
//!
//! The bridge constructs a [`NewNotification`] with
//! [`NotificationSource::Automation`] and the appropriate
//! [`NotificationKind`], publishes it through the in-tree
//! [`NotificationRouter`], and (when the caller asked for a response)
//! awaits the typed [`ResponsePayload`].  The CDP screencast / VNC
//! handoff URL the host renders into the notification surfaces in
//! `payload.extras.visual_handoff_url` so sinks that embed interactive
//! viewports can render a clickable handoff link.
//!
//! ## Handoff URLs are bearer secrets
//!
//! Whoever holds a handoff URL drives the live session behind it: a browser
//! handoff's remote view, an AMPA adapter's bound browser profile, the
//! desktop runtime's RustDesk or VNC session. A request that carries one as
//! a secret is person-answered ([`crate::person_answer`]): the URL travels
//! only in its person-answered secret channel, so it reaches the person's
//! inbox delivery and the reads made with the person's credential, every
//! other sink and read gets it redacted, and only the person can answer the
//! request. The browser handoff, and an AMPA adapter that calls
//! [`request_human_attention`] itself, opt in
//! ([`RequestHumanAttentionOpts::answer_by_person`]); the AMPA bridge
//! ([`build_ampa_new_notification`]) and the desktop wrapper
//! ([`desktop_request_human_attention`]) always do for a request that
//! carries a URL, so there it is never an ordinary extra, which every sink
//! and every read would see.
//!
//! ## Where this lives
//!
//! The bridge depends only on [`NotificationRouter`]; it has no UI,
//! transport, or session-lifecycle dependencies of its own.  Co-locating
//! it with `ah-notification-routing` keeps the dependency graph tight
//! (the JS host imports one crate, not two) and lets the bridge reuse
//! the existing `MockNotificationRouter` test scaffolding without a
//! workspace round-trip.
//!
//! ## Session idle-TTL pause integration
//!
//! Per `milestones/Browser-Automation/AH-Browser.milestones.org` § M11
//! and `specs/Automation-Session-Lifecycle.md`, the automation
//! session's idle TTL must be paused while awaiting a response and
//! resumed when the response arrives (or the await expires).  M11 ships
//! the bridge with a [`SessionTtlGuard`] hook the caller threads in;
//! the actual `Session::pause_idle_reaper()` /
//! `Session::resume_idle_reaper()` API ships with the
//! `ah-automation-sessions` crate from AH-Browser **M1** (not yet
//! materialized in this repository).  The hook is shaped so the M1
//! work is a one-line wiring change (impl `SessionTtlGuard` on
//! `Arc<Session>`).  See [`SessionTtlGuard`] for the contract.
//!
//! ## Wire shape
//!
//! ```ignore
//! use ah_notification_routing::{
//!     NotificationRecipient, NotificationRouter,
//!     request_attention::{request_human_attention, AttentionKind, RequestHumanAttentionOpts},
//! };
//! use ah_notification_routing::ContentFormat;
//!
//! # async fn example(router: &impl NotificationRouter) {
//! let opts = RequestHumanAttentionOpts {
//!     session_id: "ah-browser:run-12".into(),
//!     script: "scripts/login.js".into(),
//!     kind: AttentionKind::TwoFactor,
//!     title: "Enter the 2FA code".into(),
//!     body: Some("Code sent to **+1-555-…**".into()),
//!     body_format: ContentFormat::Markdown,
//!     urgency: ah_notification_routing::Urgency::High,
//!     expect_response: true,
//!     response_schema: None,
//!     expires_in_secs: Some(300),
//!     visual_handoff_url: Some("https://host.example/screencast/abc".into()),
//!     // The URL drives the live session for whoever holds it: the request
//!     // carrying it is answered by the person, the only one who receives it.
//!     answer_by_person: true,
//! };
//! let recipient = NotificationRecipient::User("user-1".into());
//! let resp = request_human_attention(router, recipient, "tenant-A".into(), opts, None).await;
//! # let _ = resp;
//! # }
//! ```
//!
//! See `specs/Browser-Automation/README.md` §
//! `requestHumanAttention (host bridge)` and
//! `specs/Notification-Routing.md` §
//! `requestHumanAttention JS API (Automation Sources)` for the wire
//! contract.

use crate::model::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationSource, ResponsePayload, Urgency,
};
use crate::router::{NotificationRouter, RouterError};
use chrono::Utc;

/// Caller-supplied options for [`request_human_attention`].
///
/// This mirrors the JS `RequestHumanAttentionOptions` interface in
/// `specs/Notification-Routing.md` 1:1, plus the `session_id` +
/// `script` audit fields that the host fills in (these are not part of
/// the JS interface — the host derives them from the calling
/// automation session and the running script identifier).
#[derive(Debug, Clone)]
pub struct RequestHumanAttentionOpts {
    /// Identifier of the automation session the script is running in
    /// (e.g. `ah browser` instance id, `ah desktop` instance id, AMPA
    /// install id). Populates [`NotificationSource::Automation::session_id`].
    pub session_id: String,
    /// Identifier of the script that issued the attention request (path,
    /// adapter id, script name). Populates
    /// [`NotificationSource::Automation::script`]. Recorded for audit so
    /// the inbox UI can attribute the request to a specific automation
    /// surface even when multiple scripts share a session.
    pub script: String,
    /// Kind of attention being requested.  Maps to a
    /// [`NotificationKind`] via [`AttentionKind::to_notification_kind`].
    pub kind: AttentionKind,
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body in the source's preferred format.
    pub body: Option<String>,
    /// Body content type — drives sink rendering.  Defaults to plain
    /// text at the JS surface (`'text'`); Rust callers must pass it
    /// explicitly.
    pub body_format: ContentFormat,
    /// Urgency — drives quiet-hours overrides and `FanoutMode` defaults.
    pub urgency: Urgency,
    /// When `true`, the bridge awaits the response via
    /// [`NotificationRouter::publish_and_await`] and returns
    /// `Ok(Some(payload))`.  When `false`, the bridge fires-and-forgets
    /// via [`NotificationRouter::publish`] and returns `Ok(None)`.
    pub expect_response: bool,
    /// Optional JSON Schema the response payload must validate against.
    /// Only meaningful when `expect_response == true`.
    pub response_schema: Option<serde_json::Value>,
    /// Optional caller-supplied TTL, in seconds.  When `Some(n)` we
    /// pass `expires_at = now + n seconds` into the publish body so
    /// `publish_and_await` bounds the wait by that window (and the TTL
    /// reaper expires the row even on the fire-and-forget path).  When
    /// `None`, the router's default await window applies.
    pub expires_in_secs: Option<u32>,
    /// CDP screencast / VNC URL the host embeds in
    /// `payload.extras.visual_handoff_url`.  Sinks that surface
    /// interactive viewports (WebUI inbox, chat session with rich
    /// embeds) render it as a clickable link.  Sinks that don't render
    /// it (SMS, basic webhook) ignore it.  With [`Self::answer_by_person`]
    /// it is the request's secret, which reaches the person alone (see the
    /// module documentation).
    pub visual_handoff_url: Option<String>,
    /// Only the person may answer: marks the notification person-answered
    /// (`payload.extras.answer_by = "person"`, [`crate::person_answer`]) in
    /// the insert that creates it, so an ordinary answer (an agent's
    /// `/respond`, a store write through this crate) is refused. Set for a
    /// browser handoff, and for an AMPA adapter's request through this helper
    /// (see [`ampa_request_human_attention`]): its `visual_handoff_url` is
    /// then the secret the person's answer is bound to.
    pub answer_by_person: bool,
}

/// Discriminator for the kind of attention being requested.
///
/// Maps to a [`NotificationKind`] via
/// [`Self::to_notification_kind`].  The JS surface accepts only the
/// first four variants (matching the spec's `'two_factor' | 'captcha'
/// | 'login_expired' | 'attention'` union); the `AccountFlagged` and
/// `TosPrompt` variants are reserved for AMPA UI-automation adapters
/// that need finer-grained intent classification — they collapse onto
/// [`NotificationKind::AutomationAttention`] at the router boundary so
/// existing routes continue to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionKind {
    /// Two-factor code prompt (SMS, TOTP, hardware key, ...).
    TwoFactor,
    /// CAPTCHA challenge.
    Captcha,
    /// Login expired; cookies cleared, re-auth flow needed.
    LoginExpired,
    /// Catch-all: ambiguous UI state, manual takeover, etc.
    Attention,
    /// AMPA adapter signalled an account-flagged warning (carrier-side
    /// content review, shadow-ban, etc.).  Collapses to
    /// [`NotificationKind::AutomationAttention`] at the router boundary.
    AccountFlagged,
    /// AMPA adapter encountered a Terms-of-Service prompt that needs
    /// human acknowledgement.  Collapses to
    /// [`NotificationKind::AutomationAttention`] at the router boundary.
    TosPrompt,
}

impl AttentionKind {
    /// Project this kind onto a [`NotificationKind`].
    ///
    /// The first four variants map 1:1; the AMPA-only variants
    /// (`AccountFlagged`, `TosPrompt`) collapse onto the catch-all
    /// `AutomationAttention` discriminator so existing router rules
    /// keyed off `AutomationAttention` keep matching them.  The original
    /// `AttentionKind` is preserved verbatim in
    /// `payload.extras.attention_kind` so downstream UIs can
    /// re-discriminate without inventing a new kind.
    pub fn to_notification_kind(self) -> NotificationKind {
        match self {
            Self::TwoFactor => NotificationKind::AutomationTwoFactor,
            Self::Captcha => NotificationKind::AutomationCaptcha,
            Self::LoginExpired => NotificationKind::AutomationLoginExpired,
            Self::Attention | Self::AccountFlagged | Self::TosPrompt => {
                NotificationKind::AutomationAttention
            }
        }
    }

    /// Stable lower-snake string used as the
    /// `payload.extras.attention_kind` discriminator.  Preserves the
    /// original [`AttentionKind`] across the
    /// [`Self::to_notification_kind`] projection so downstream UIs can
    /// re-discriminate AMPA-only intents (`account_flagged`,
    /// `tos_prompt`) from the catch-all `attention`.
    pub fn as_extras_str(self) -> &'static str {
        match self {
            Self::TwoFactor => "two_factor",
            Self::Captcha => "captcha",
            Self::LoginExpired => "login_expired",
            Self::Attention => "attention",
            Self::AccountFlagged => "account_flagged",
            Self::TosPrompt => "tos_prompt",
        }
    }
}

/// Hook the host threads in so the bridge can pause + resume the
/// automation session's idle TTL while a response is pending.
///
/// Per `milestones/Browser-Automation/AH-Browser.milestones.org` § M11
/// and `specs/Automation-Session-Lifecycle.md`, the session's
/// idle reaper must NOT fire while the script is awaiting a
/// `requestHumanAttention` response — the user could be away from
/// keyboard for minutes between receiving the alert and typing a 2FA
/// code, and reaping the session mid-wait would invalidate the script's
/// `await`.
///
/// The bridge calls [`Self::pause_idle_reaper`] before issuing the
/// publish and [`Self::resume_idle_reaper`] in a drop guard so the
/// resume fires on **every** exit path (resolve, timeout, panic).
///
/// ## Wiring status
///
/// `Session::pause_idle_reaper()` / `Session::resume_idle_reaper()`
/// ship with the `ah-automation-sessions` crate from AH-Browser **M1**;
/// that crate is not yet materialized in this repository as of M11.
/// Callers who don't yet have a session API pass `None` for the guard
/// argument — the bridge then no-ops the TTL pause, identical to the
/// behavior before M1 lands.  Once M1 ships, the integration is a
/// one-line `impl SessionTtlGuard for Arc<Session>` and a `Some(...)`
/// at the call site; no further bridge changes are needed.
pub trait SessionTtlGuard: Send + Sync {
    /// Pause the session's idle reaper.  Idempotent: calling twice
    /// stacks the pause count so concurrent awaits compose.
    fn pause_idle_reaper(&self);
    /// Resume the session's idle reaper.  Idempotent: calling more
    /// times than `pause_idle_reaper` was called is a no-op (the
    /// reaper resumes once the stacked pause count reaches zero).
    fn resume_idle_reaper(&self);
}

/// RAII guard that resumes the session's idle reaper on drop.  Used
/// internally by [`request_human_attention`] so the resume fires on
/// every exit path — success, [`RouterError::Timeout`], or panic in
/// the awaited future.
struct TtlPauseGuard<'a> {
    guard: Option<&'a dyn SessionTtlGuard>,
}

impl<'a> TtlPauseGuard<'a> {
    fn new(guard: Option<&'a dyn SessionTtlGuard>) -> Self {
        if let Some(g) = guard {
            g.pause_idle_reaper();
        }
        Self { guard }
    }
}

impl Drop for TtlPauseGuard<'_> {
    fn drop(&mut self) {
        if let Some(g) = self.guard {
            g.resume_idle_reaper();
        }
    }
}

/// Publish an attention request and (when [`RequestHumanAttentionOpts::expect_response`]
/// is `true`) await the response.
///
/// Returns:
///   * `Ok(Some(payload))` when `expect_response == true` and a response
///     arrives within the `expires_in_secs` window (or the router's
///     default window when none was supplied).
///   * `Ok(None)` when `expect_response == false`; the publish is
///     fire-and-forget and the bridge returns as soon as the router's
///     `publish` call resolves.
///   * `Err(RouterError::Timeout(notification_id))` when the wait
///     window elapsed without a response.
///   * `Err(other RouterError)` on transport / store / sink errors.
///
/// `recipient` and `org_id` are passed by the caller to make the
/// bridge work with any [`NotificationRouter`] implementation; the
/// in-tree [`crate::router::BasicNotificationRouter`] already carries
/// its own `org_id` and ignores the argument here — we accept it
/// at the signature level so a future router that doesn't pin
/// tenancy at construction time can use the same surface.
///
/// The `session_ttl_guard` is the optional
/// [`SessionTtlGuard`] hook the host threads in to pause + resume the
/// automation session's idle reaper around the await.  See
/// [`SessionTtlGuard`] for the contract.
///
/// ### Note on the `org_id` argument
///
/// The argument is currently informational: the trait-based router
/// holds the tenant context.  We keep the argument for parity with the
/// REST surface and as a forward-compatible hook for routers that
/// don't pin tenancy at construction.  Once the JS / IPC layer
/// arrives (M2/M3 of AH-Browser), the host will validate the tenant
/// against the calling session's tenant before invoking the bridge.
pub async fn request_human_attention(
    router: &impl NotificationRouter,
    recipient: NotificationRecipient,
    org_id: String,
    opts: RequestHumanAttentionOpts,
    session_ttl_guard: Option<&dyn SessionTtlGuard>,
) -> Result<Option<ResponsePayload>, RouterError> {
    // `org_id` is currently informational; the trait-based router
    // pins it at construction.  Touch the binding so clippy doesn't
    // flag the unused-parameter warning, and keep the doc comment
    // above honest.
    let _ = org_id;

    let body = build_new_notification(&recipient, &opts);
    let expect_response = opts.expect_response;

    // Install the TTL pause guard before issuing the publish so the
    // session's idle reaper stays paused for the entire round trip,
    // including the brief publish window before the awaiter is
    // registered.  Dropped on every exit path (success, timeout,
    // error, panic).
    let _ttl_guard = TtlPauseGuard::new(session_ttl_guard);

    if expect_response {
        let resolved = router.publish_and_await(body).await?;
        Ok(Some(resolved.response))
    } else {
        let _ = router.publish(body).await?;
        Ok(None)
    }
}

/// [`request_human_attention`] for a host that is **not** the process serving
/// the response API but shares its notification store — `ah browser
/// run-script`, publishing into the local daemon's database while the person
/// answers through the daemon (`specs/Browser-Automation/README.md` §
/// "`requestHumanAttention` (host bridge)").
///
/// The notification is always published with `expect_response = true`: a
/// handoff waits for the person to say they are done even when the script
/// wants no payload back ([`RequestHumanAttentionOpts::expect_response`] then
/// only decides what the script receives, which is the host's business).
/// `on_published` runs once the notification is persisted and routed, before
/// the wait, so the host can link the live view and its measurements to the
/// notification id. The wait reads the store
/// ([`crate::router::await_response_in_store`]), bounded by
/// `expires_in_secs` (or [`crate::router::DEFAULT_AWAIT_TIMEOUT`]); the
/// session's idle TTL is paused for the whole round trip, exactly as in
/// [`request_human_attention`].
///
/// Dropping the returned future (the requester was cancelled) leaves the
/// notification open; the caller retracts it
/// ([`crate::router::retract_open_notification`]).
pub async fn request_human_attention_via_store<F>(
    router: &crate::router::BasicNotificationRouter,
    recipient: NotificationRecipient,
    opts: RequestHumanAttentionOpts,
    session_ttl_guard: Option<&dyn SessionTtlGuard>,
    poll_interval: std::time::Duration,
    on_published: F,
) -> Result<crate::router::ResolvedNotification, RouterError>
where
    F: FnOnce(&crate::model::Notification) + Send,
{
    request_human_attention_via_store_with_extras(
        router,
        recipient,
        opts,
        serde_json::Map::new(),
        session_ttl_guard,
        poll_interval,
        on_published,
    )
    .await
}

/// [`request_human_attention_via_store`] with `extras` added to the
/// notification's `payload.extras` in the insert that creates it (a key the
/// bridge writes itself, such as `visual_handoff_url` or `answer_by`, is
/// never replaced). A browser host the daemon runs for an agent session names
/// that session here (`crate::session_handoff::RAISED_BY_SESSION_EXTRAS_KEY`),
/// so the record is attributed from its first moment.
pub async fn request_human_attention_via_store_with_extras<F>(
    router: &crate::router::BasicNotificationRouter,
    recipient: NotificationRecipient,
    opts: RequestHumanAttentionOpts,
    extras: serde_json::Map<String, serde_json::Value>,
    session_ttl_guard: Option<&dyn SessionTtlGuard>,
    poll_interval: std::time::Duration,
    on_published: F,
) -> Result<crate::router::ResolvedNotification, RouterError>
where
    F: FnOnce(&crate::model::Notification) + Send,
{
    let mut body = build_new_notification(&recipient, &opts);
    if let Some(own) = body.payload.extras.as_object_mut() {
        for (key, value) in extras {
            own.entry(key).or_insert(value);
        }
    }
    body.expect_response = true;
    if body.expires_at.is_none() {
        body.expires_at = Utc::now().checked_add_signed(
            chrono::Duration::from_std(crate::router::DEFAULT_AWAIT_TIMEOUT)
                .unwrap_or_else(|_| chrono::Duration::seconds(300)),
        );
    }
    let deadline = body.expires_at;
    let _ttl_guard = TtlPauseGuard::new(session_ttl_guard);
    let notification = router.publish(body).await?;
    on_published(&notification);
    crate::router::await_response_in_store(
        router.store(),
        router.org_id(),
        notification.id,
        deadline,
        poll_interval,
    )
    .await
}

/// Whether `url`, the handoff URL of a request, carries a secret. An empty
/// URL opens nothing: its request stays ordinary, rather than becoming one
/// only the person may answer with no secret to bind the answer to, which
/// nobody could answer ([`crate::person_answer::PersonAnswerError::NoSecret`]).
fn carries_handoff_secret(url: &str) -> bool {
    !url.is_empty()
}

/// Build the [`NewNotification`] body the router consumes from a
/// [`RequestHumanAttentionOpts`].  Pulled out so tests can assert the
/// exact shape without round-tripping through a router.
pub fn build_new_notification(
    recipient: &NotificationRecipient,
    opts: &RequestHumanAttentionOpts,
) -> NewNotification {
    // Render extras as a JSON object so additional well-known keys can
    // be added in future milestones without breaking the wire format.
    let mut extras = serde_json::Map::new();
    extras.insert(
        "attention_kind".to_string(),
        serde_json::Value::String(opts.kind.as_extras_str().to_string()),
    );
    if opts.answer_by_person {
        // The URL is the secret the person's answer is bound to: it travels
        // in the person-answered secret channel.
        crate::person_answer::mark_person_answered(&mut extras, opts.visual_handoff_url.as_deref());
    } else if let Some(url) = &opts.visual_handoff_url {
        extras.insert(
            crate::person_answer::VISUAL_HANDOFF_URL_EXTRAS_KEY.to_string(),
            serde_json::Value::String(url.clone()),
        );
    }
    let extras = serde_json::Value::Object(extras);

    let payload = NotificationPayload {
        title: opts.title.clone(),
        body: opts.body.clone(),
        body_format: opts.body_format,
        attachments: Vec::new(),
        extras,
    };

    let expires_at = opts.expires_in_secs.and_then(|secs| {
        // Cap the cast at i64 so a pathological u32 doesn't wrap.  Even
        // u32::MAX seconds (~136 years) fits in i64.
        let secs = i64::from(secs);
        Utc::now().checked_add_signed(chrono::Duration::seconds(secs))
    });

    NewNotification {
        recipient: recipient.clone(),
        kind: opts.kind.to_notification_kind(),
        urgency: opts.urgency,
        source: NotificationSource::Automation {
            session_id: opts.session_id.clone(),
            script: opts.script.clone(),
        },
        // Scripts can quote arbitrary browser or desktop content in the payload.
        trust: crate::model::Trust::External,
        payload,
        expect_response: opts.expect_response,
        response_schema: opts.response_schema.clone(),
        expires_at,
        correlation_id: None,
        idempotency_key: None,
    }
}

// ---------------------------------------------------------------------------
// Desktop-flavoured wrapper (Computer-Use M9)
// ---------------------------------------------------------------------------

/// Caller-supplied options for [`desktop_request_human_attention`].
///
/// Computer-Use **M9** — the desktop-runtime cousin of
/// [`RequestHumanAttentionOpts`]. The shape is a strict subset plus a
/// `visual_handoff_url` override slot: the desktop runtime should
/// populate this from the active RustDesk session (or VNC fallback on
/// Linux) before calling the wrapper, but callers without a
/// session-discovery API yet can pass `None` and the wrapper omits the
/// URL from the underlying [`NewNotification`].
///
/// The other audit fields ([`Self::session_id`] / [`Self::script`]) are
/// passed through verbatim to
/// [`RequestHumanAttentionOpts::session_id`] /
/// [`RequestHumanAttentionOpts::script`] so the inbox UI keeps
/// attributing the request to the calling desktop session.
#[derive(Debug, Clone)]
pub struct DesktopAttentionOpts {
    /// Identifier of the desktop automation session the script is running
    /// in (e.g. an `ah desktop` instance id).
    pub session_id: String,
    /// Identifier of the script that issued the attention request
    /// (path, adapter id, script name).
    pub script: String,
    /// Kind of attention being requested.
    pub kind: AttentionKind,
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body in the source's preferred format.
    pub body: Option<String>,
    /// Body content type — drives sink rendering.
    pub body_format: ContentFormat,
    /// Urgency — drives quiet-hours overrides and `FanoutMode` defaults.
    pub urgency: Urgency,
    /// When `true`, the bridge awaits the response; when `false`, it
    /// fires-and-forgets.
    pub expect_response: bool,
    /// Optional JSON Schema the response payload must validate against.
    /// Only meaningful when `expect_response == true`.
    pub response_schema: Option<serde_json::Value>,
    /// Optional caller-supplied TTL, in seconds.
    pub expires_in_secs: Option<u32>,
    /// Visual handoff URL the host embeds in
    /// `payload.extras.visual_handoff_url`. Per the M9 spec, the
    /// desktop runtime populates this from the active RustDesk session
    /// (or VNC fallback on Linux); callers without a session-discovery
    /// API yet pass `None`.  It drives the live desktop session for
    /// whoever holds it, so a request carrying one is person-answered and
    /// the URL reaches the person alone
    /// ([`desktop_request_human_attention`]).
    pub visual_handoff_url: Option<String>,
}

/// Trait the desktop runtime implements to surface the URL of the
/// active RustDesk session (or VNC fallback) to
/// [`desktop_request_human_attention`].
///
/// The desktop runtime threads an implementation in when calling the
/// wrapper, so the wrapper can populate
/// [`DesktopAttentionOpts::visual_handoff_url`] when the caller didn't
/// supply one explicitly. Today no in-tree session abstraction
/// surfaces this URL, so production code passes `None` for the
/// resolver argument — the wrapper then leaves the URL untouched.
///
/// See `milestones/Computer-Use/Computer-Use.milestones.org` § M9
/// for the wire contract.
pub trait DesktopHandoffUrlResolver: Send + Sync {
    /// Return the visual handoff URL for the current desktop session,
    /// or `None` when no remote-view session is running.
    fn visual_handoff_url(&self) -> Option<String>;
}

/// Desktop-flavoured wrapper over [`request_human_attention`].
///
/// Implements **Computer-Use M9** — the host bridge for
/// `ah.requestHumanAttention(opts)` invoked from the desktop scripting
/// runtime. The wrapper:
///
///   1. Resolves the visual handoff URL from
///      [`DesktopAttentionOpts::visual_handoff_url`] when the caller
///      supplied one, otherwise from `handoff_resolver` (when both are
///      `None`, or the URL is empty, it is omitted from the underlying
///      notification).
///   2. Marks a request that carries a URL person-answered
///      ([`RequestHumanAttentionOpts::answer_by_person`]): the URL drives
///      the live desktop session for whoever holds it, so it travels only
///      in the person-answered secret channel, and only the person answers
///      the request (see the module documentation).
///   3. Builds the [`RequestHumanAttentionOpts`] body and dispatches
///      through [`request_human_attention`], so the session TTL pause
///      guard and the publish/await semantics are identical to the
///      browser-automation surface.
///
/// See `specs/Computer-Use/Computer-Use.md` § Human-attention
/// handoff API for the user-facing JS surface.
pub async fn desktop_request_human_attention(
    router: &impl NotificationRouter,
    recipient: NotificationRecipient,
    org_id: String,
    opts: DesktopAttentionOpts,
    handoff_resolver: Option<&dyn DesktopHandoffUrlResolver>,
    session_ttl_guard: Option<&dyn SessionTtlGuard>,
) -> Result<Option<ResponsePayload>, RouterError> {
    let visual_handoff_url = match opts.visual_handoff_url {
        Some(url) => Some(url),
        None => handoff_resolver.and_then(|r| r.visual_handoff_url()),
    }
    .filter(|url| carries_handoff_secret(url));
    // The URL is a bearer secret: a request carrying one is answered by the
    // person alone, and the URL reaches only them.
    let answer_by_person = visual_handoff_url.is_some();

    let inner = RequestHumanAttentionOpts {
        session_id: opts.session_id,
        script: opts.script,
        kind: opts.kind,
        title: opts.title,
        body: opts.body,
        body_format: opts.body_format,
        urgency: opts.urgency,
        expect_response: opts.expect_response,
        response_schema: opts.response_schema,
        expires_in_secs: opts.expires_in_secs,
        visual_handoff_url,
        answer_by_person,
    };

    request_human_attention(router, recipient, org_id, inner, session_ttl_guard).await
}

// ---------------------------------------------------------------------------
// AMPA adapter-side bridge (AMPA v1.1 Milestone E.3)
// ---------------------------------------------------------------------------

/// Caller-supplied options for [`ampa_request_human_attention`].
///
/// AMPA v1.1 **Milestone E.3** — the adapter-side cousin of
/// [`RequestHumanAttentionOpts`]. The shape differs in two structural
/// ways:
///
///   1. Source identity: instead of an automation session_id + script
///      pair, AMPA adapters publish under
///      [`NotificationSource::AmpaAdapter`] keyed by the
///      [`Self::install_id`] (the `ChatOrgInstallId` stringified) and
///      the channel type ([`Self::adapter`]).  The inbox UI attributes
///      the request to the AMPA install rather than to an automation
///      session.
///
///   2. Kind mapping: [`AttentionKind`] projects onto AMPA-specific
///      [`NotificationKind`] variants via
///      [`AttentionKind::to_ampa_notification_kind`] —
///      [`AttentionKind::AccountFlagged`] maps to
///      [`NotificationKind::AmpaAccountFlagged`] (a distinct kind
///      because it may affect platform standing); every other variant
///      collapses onto [`NotificationKind::AmpaAttention`].  The
///      original discriminator is preserved in
///      `payload.extras.attention_kind` so downstream UIs can
///      re-discriminate.
///
/// See `specs/Agent-Messaging-and-Presence-Adapters.md` § 5.2
/// (`inbound/human_attention` row) for the wire contract and
/// `specs/Notification-Routing.md` § "Per-Sink Configuration
/// Reference" for the AMPA notification kinds.
#[derive(Debug, Clone)]
pub struct AmpaAttentionOpts {
    /// `ChatOrgInstallId` stringified — the unique identifier of the
    /// AMPA install on this host.  Populates
    /// [`NotificationSource::AmpaAdapter::install_id`].
    pub install_id: String,
    /// The adapter's channel type (e.g. `"twitter"`, `"mastodon"`,
    /// `"discord"`).  Populates
    /// [`NotificationSource::AmpaAdapter::adapter`] so the inbox UI can
    /// surface a per-adapter icon / label.
    pub adapter: String,
    /// Kind of attention being requested.  Maps to a
    /// [`NotificationKind`] via
    /// [`AttentionKind::to_ampa_notification_kind`].
    pub kind: AttentionKind,
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body in the source's preferred format.
    pub body: Option<String>,
    /// Body content type — drives sink rendering.
    pub body_format: ContentFormat,
    /// Urgency — drives quiet-hours overrides and `FanoutMode` defaults.
    pub urgency: Urgency,
    /// When `true`, the bridge awaits the response via
    /// [`NotificationRouter::publish_and_await`] and returns
    /// `Ok(Some(payload))`; when `false`, the bridge fires-and-forgets
    /// via [`NotificationRouter::publish`] and returns `Ok(None)`.
    pub expect_response: bool,
    /// Optional JSON Schema the response payload must validate against.
    /// Only meaningful when `expect_response == true`.
    pub response_schema: Option<serde_json::Value>,
    /// Optional caller-supplied TTL, in seconds.  When `Some(n)` the
    /// bridge passes `expires_at = now + n seconds` into the publish
    /// body so `publish_and_await` bounds the wait by that window (and
    /// the TTL reaper expires the row even on the fire-and-forget
    /// path).  When `None`, the router's default await window applies.
    pub expires_in_secs: Option<u32>,
    /// Optional URL the host renders into the notification so the
    /// person can see and take over the adapter's current UI state
    /// (typically the bound browser profile's CDP-screencast or VNC
    /// view).  It drives that live session for whoever holds it, so it
    /// is a bearer secret: a request carrying one is person-answered,
    /// and the URL travels only in its person-answered secret channel
    /// (`payload.extras.visual_handoff_url` of the person's inbox
    /// delivery and credentialed reads, redacted for every other sink
    /// and read; see the module documentation).
    pub visual_handoff_url: Option<String>,
}

impl AttentionKind {
    /// Project this kind onto an AMPA-side [`NotificationKind`].
    ///
    /// [`AttentionKind::AccountFlagged`] is the only variant that maps
    /// to its own distinct kind ([`NotificationKind::AmpaAccountFlagged`])
    /// because it may affect the operator's platform standing
    /// (shadow-ban, content review) and operators routinely route it
    /// through escalated sinks (paging, SMS) while letting the rest of
    /// the AMPA attention bucket flow through the inbox.  Every other
    /// variant collapses onto [`NotificationKind::AmpaAttention`]; the
    /// original discriminator is preserved verbatim in
    /// `payload.extras.attention_kind` (see
    /// [`AttentionKind::as_extras_str`]) so downstream UIs can
    /// re-discriminate without inventing a new kind.
    pub fn to_ampa_notification_kind(self) -> NotificationKind {
        match self {
            Self::AccountFlagged => NotificationKind::AmpaAccountFlagged,
            Self::TwoFactor
            | Self::Captcha
            | Self::LoginExpired
            | Self::Attention
            | Self::TosPrompt => NotificationKind::AmpaAttention,
        }
    }
}

/// Build the [`NewNotification`] body the router consumes from an
/// [`AmpaAttentionOpts`].  Pulled out so tests can assert the exact
/// shape without round-tripping through a router.  A request carrying a
/// handoff URL is person-answered ([`AmpaAttentionOpts::visual_handoff_url`]).
pub fn build_ampa_new_notification(
    recipient: &NotificationRecipient,
    opts: &AmpaAttentionOpts,
) -> NewNotification {
    let mut extras = serde_json::Map::new();
    extras.insert(
        "attention_kind".to_string(),
        serde_json::Value::String(opts.kind.as_extras_str().to_string()),
    );
    // The handoff URL drives the adapter's browser session for whoever holds
    // it: it travels only in the person-answered secret channel, for every
    // AMPA kind (`AmpaAccountFlagged`, which operators route through
    // escalated sinks, included), never as an ordinary extra.
    let handoff_url = opts.visual_handoff_url.as_deref().filter(|url| carries_handoff_secret(url));
    if handoff_url.is_some() {
        crate::person_answer::mark_person_answered(&mut extras, handoff_url);
    }
    let extras = serde_json::Value::Object(extras);

    let payload = NotificationPayload {
        title: opts.title.clone(),
        body: opts.body.clone(),
        body_format: opts.body_format,
        attachments: Vec::new(),
        extras,
    };

    let expires_at = opts.expires_in_secs.and_then(|secs| {
        let secs = i64::from(secs);
        Utc::now().checked_add_signed(chrono::Duration::seconds(secs))
    });

    NewNotification {
        recipient: recipient.clone(),
        kind: opts.kind.to_ampa_notification_kind(),
        urgency: opts.urgency,
        source: NotificationSource::AmpaAdapter {
            install_id: opts.install_id.clone(),
            adapter: opts.adapter.clone(),
        },
        // Adapter provenance does not make the relayed message AH-authored.
        trust: crate::model::Trust::External,
        payload,
        expect_response: opts.expect_response,
        response_schema: opts.response_schema.clone(),
        expires_at,
        correlation_id: None,
        idempotency_key: None,
    }
}

/// AMPA adapter-side bridge for `inbound/human_attention` — publishes
/// a [`Notification`](crate::model::Notification) carrying
/// [`NotificationSource::AmpaAdapter`] and the appropriate
/// AMPA-specific [`NotificationKind`], then (when
/// [`AmpaAttentionOpts::expect_response`] is `true`) awaits the typed
/// [`ResponsePayload`].
///
/// This is the AMPA cousin of [`request_human_attention`]: it reuses
/// the same router surface but populates a different source identity +
/// kind mapping per AMPA v1.1 Milestone E.3 (see the AMPA spec § 5.2,
/// `specs/Agent-Messaging-and-Presence-Adapters.md`).
///
/// Returns:
///   * `Ok(Some(payload))` when `expect_response == true` and a
///     response arrives within the `expires_in_secs` window.
///   * `Ok(None)` when `expect_response == false`; the publish is
///     fire-and-forget.
///   * `Err(RouterError::Timeout(notification_id))` when the wait
///     window elapsed without a response.
///   * `Err(other RouterError)` on transport / store / sink errors.
///
/// A request carrying a handoff URL is person-answered
/// ([`AmpaAttentionOpts::visual_handoff_url`]): the person answers it from
/// the signed-in inbox, and an ordinary answer (the adapter's, an agent's,
/// an inline sink response) is refused with
/// [`RouterError::PersonAnswerRequired`].
///
/// Unlike [`request_human_attention`], this surface does **not** take
/// a [`SessionTtlGuard`] hook — AMPA UI-automation adapters that bind
/// to a browser / desktop session should call the helper
/// [`request_human_attention`] directly (with their session id +
/// guard) when they want the underlying automation session's idle TTL
/// paused. Such a request carries the session's handoff URL, so it must
/// set [`RequestHumanAttentionOpts::answer_by_person`]: the URL then
/// travels in the person-answered secret channel, as it does here. Left
/// unset, the URL is an ordinary extra, which every sink is handed and
/// every read returns.  This helper is the simpler bridge for adapters that
/// publish notifications without a bound automation session (e.g.
/// chat-only AMPA adapters that surface rate-limit warnings or
/// account-flagged alerts).
pub async fn ampa_request_human_attention<R: NotificationRouter>(
    router: &R,
    recipient: NotificationRecipient,
    org_id: String,
    opts: AmpaAttentionOpts,
) -> Result<Option<ResponsePayload>, RouterError> {
    // `org_id` is currently informational; the trait-based router
    // pins it at construction.  Touch the binding so clippy doesn't
    // flag the unused-parameter warning, keeping the surface
    // forward-compatible with multi-tenant routers.
    let _ = org_id;

    let body = build_ampa_new_notification(&recipient, &opts);
    let expect_response = opts.expect_response;

    if expect_response {
        let resolved = router.publish_and_await(body).await?;
        Ok(Some(resolved.response))
    } else {
        let _ = router.publish(body).await?;
        Ok(None)
    }
}

/// Caller-supplied options for [`ampa_publish_rate_limit`].
///
/// AMPA v1.1 Milestone E.3 — a companion to [`AmpaAttentionOpts`] for
/// the [`NotificationKind::AmpaRateLimit`] kind, which adapters emit
/// when the upstream platform has rate-limited the install (e.g.
/// Twitter API quota exhausted, Mastodon instance throttle).  Unlike
/// the attention surface, this is strictly fire-and-forget: the
/// operator sees the warning in their inbox, but the adapter is not
/// blocked waiting for a response — the rate limit clears on its own
/// or the operator escalates manually.
#[derive(Debug, Clone)]
pub struct AmpaRateLimitOpts {
    /// `ChatOrgInstallId` stringified — see
    /// [`AmpaAttentionOpts::install_id`].
    pub install_id: String,
    /// The adapter's channel type — see
    /// [`AmpaAttentionOpts::adapter`].
    pub adapter: String,
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body — typically describes which API surface was rate
    /// limited and any retry-after hint surfaced by the platform.
    pub body: Option<String>,
    /// Urgency.  Defaults at the spec level to `Low` for transient
    /// limits and `Medium` when the limit blocks user-visible work.
    pub urgency: Urgency,
    /// Optional carrier-side rate-limit clearance time, surfaced in
    /// `payload.extras.current_rate_limited_until` (RFC 3339).  Sinks
    /// that render countdowns can use it; sinks that don't ignore it.
    pub current_rate_limited_until: Option<chrono::DateTime<chrono::Utc>>,
}

/// Build the [`NewNotification`] body the router consumes from an
/// [`AmpaRateLimitOpts`].  Pulled out so tests can assert the exact
/// shape without round-tripping through a router.
pub fn build_ampa_rate_limit_notification(
    recipient: &NotificationRecipient,
    opts: &AmpaRateLimitOpts,
) -> NewNotification {
    let mut extras = serde_json::Map::new();
    if let Some(ts) = opts.current_rate_limited_until {
        extras.insert(
            "current_rate_limited_until".to_string(),
            serde_json::Value::String(ts.to_rfc3339()),
        );
    }
    let extras = serde_json::Value::Object(extras);

    let payload = NotificationPayload {
        title: opts.title.clone(),
        body: opts.body.clone(),
        body_format: ContentFormat::Text,
        attachments: Vec::new(),
        extras,
    };

    NewNotification {
        recipient: recipient.clone(),
        kind: NotificationKind::AmpaRateLimit,
        urgency: opts.urgency,
        source: NotificationSource::AmpaAdapter {
            install_id: opts.install_id.clone(),
            adapter: opts.adapter.clone(),
        },
        // The adapter supplies the title and body, including carrier responses.
        trust: crate::model::Trust::External,
        payload,
        expect_response: false,
        response_schema: None,
        expires_at: None,
        correlation_id: None,
        idempotency_key: None,
    }
}

/// AMPA adapter-side bridge for rate-limit warnings.  Publishes a
/// fire-and-forget [`Notification`](crate::model::Notification)
/// carrying [`NotificationKind::AmpaRateLimit`] and
/// [`NotificationSource::AmpaAdapter`].
///
/// The notification surfaces in the operator's inbox; the adapter is
/// not blocked on a response (the upstream rate limit clears on its
/// own).  See `specs/Notification-Routing.md` §
/// "Per-Sink Configuration Reference" for the AMPA rate-limit kind.
pub async fn ampa_publish_rate_limit<R: NotificationRouter>(
    router: &R,
    recipient: NotificationRecipient,
    org_id: String,
    opts: AmpaRateLimitOpts,
) -> Result<(), RouterError> {
    // `org_id` informational; see [`ampa_request_human_attention`].
    let _ = org_id;

    let body = build_ampa_rate_limit_notification(&recipient, &opts);
    let _ = router.publish(body).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Notification, NotificationState};
    use crate::publish_await::{AwaitCancellation, AwaitOutcome, PendingAwaitRegistry};
    use crate::router::ResolvedNotification;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use uuid::Uuid;

    /// Test-only mock router that records publish/publish_and_await calls
    /// and either resolves them with a caller-supplied
    /// [`ResponsePayload`] or holds them open until the test drops the
    /// router (so timeout paths can fire deterministically under
    /// `tokio::time::pause`).
    ///
    /// Not exported beyond `#[cfg(test)]` — production callers use
    /// [`BasicNotificationRouter`](crate::router::BasicNotificationRouter).
    #[derive(Clone)]
    struct MockNotificationRouter {
        recorded: Arc<Mutex<Vec<NewNotification>>>,
        /// When `Some`, every `publish_and_await` resolves with the
        /// payload after the response delay elapses (so the test can
        /// observe the bridge's await path).  When `None`, the future
        /// holds open forever — used for timeout tests.
        canned_response: Option<ResponsePayload>,
    }

    impl MockNotificationRouter {
        fn new(canned_response: Option<ResponsePayload>) -> Self {
            Self {
                recorded: Arc::new(Mutex::new(Vec::new())),
                canned_response,
            }
        }

        fn recorded(&self) -> Vec<NewNotification> {
            self.recorded.lock().expect("recorded mutex poisoned").clone()
        }

        fn into_notification(body: &NewNotification) -> Notification {
            // The mock doesn't actually persist anything; we only need
            // a `Notification` that round-trips through
            // `ResolvedNotification` in `publish_and_await`.
            Notification {
                id: Uuid::now_v7(),
                org_id: "tenant-A".to_string(),
                recipient: body.recipient.clone(),
                kind: body.kind,
                urgency: body.urgency,
                source: body.source.clone(),
                trust: body.trust,
                payload: body.payload.clone(),
                expect_response: body.expect_response,
                response_schema: body.response_schema.clone(),
                state: NotificationState::Completed,
                created_at: chrono::Utc::now(),
                expires_at: body.expires_at,
                completed_at: Some(chrono::Utc::now()),
                correlation_id: body.correlation_id.clone(),
                idempotency_key: body.idempotency_key.clone(),
            }
        }
    }

    #[async_trait]
    impl NotificationRouter for MockNotificationRouter {
        async fn publish(&self, body: NewNotification) -> Result<Notification, RouterError> {
            let snapshot = body.clone();
            self.recorded.lock().expect("recorded mutex poisoned").push(body);
            Ok(Self::into_notification(&snapshot))
        }

        async fn publish_and_await(
            &self,
            body: NewNotification,
        ) -> Result<ResolvedNotification, RouterError> {
            let snapshot = body.clone();
            self.recorded.lock().expect("recorded mutex poisoned").push(body);
            match &self.canned_response {
                Some(payload) => {
                    let notif = Self::into_notification(&snapshot);
                    // Yield once so test code observes the await
                    // suspension before resolution — matches the
                    // BasicNotificationRouter's async cadence.
                    tokio::task::yield_now().await;
                    Ok(ResolvedNotification {
                        notification: notif,
                        response: payload.clone(),
                        responded_via_sink: "test-sink".to_string(),
                        responded_at: chrono::Utc::now(),
                    })
                }
                None => {
                    // Block forever (until the caller's timeout fires
                    // or the test drops the router).  Use a oneshot
                    // we never resolve so `tokio::time::pause` can
                    // advance the clock in tests.
                    let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
                    let _ = rx.await; // suspends until cancelled
                    Err(RouterError::Cancelled("mock never resolves".to_string()))
                }
            }
        }
    }

    /// Test guard that counts pause/resume calls so the integration
    /// test can assert the TTL hook fires symmetrically across every
    /// exit path.
    #[derive(Default)]
    struct CountingTtlGuard {
        pauses: AtomicUsize,
        resumes: AtomicUsize,
    }

    impl CountingTtlGuard {
        fn pauses(&self) -> usize {
            self.pauses.load(Ordering::SeqCst)
        }
        fn resumes(&self) -> usize {
            self.resumes.load(Ordering::SeqCst)
        }
    }

    impl SessionTtlGuard for CountingTtlGuard {
        fn pause_idle_reaper(&self) {
            self.pauses.fetch_add(1, Ordering::SeqCst);
        }
        fn resume_idle_reaper(&self) {
            self.resumes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn sample_opts() -> RequestHumanAttentionOpts {
        RequestHumanAttentionOpts {
            session_id: "ah-browser:run-1".to_string(),
            script: "scripts/login.js".to_string(),
            kind: AttentionKind::TwoFactor,
            title: "Enter 2FA code".to_string(),
            body: Some("Sent to +1-555-…".to_string()),
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: true,
            response_schema: None,
            expires_in_secs: None,
            visual_handoff_url: Some("https://host.example/screencast/abc".to_string()),
            answer_by_person: false,
        }
    }

    fn sample_recipient() -> NotificationRecipient {
        NotificationRecipient::User("user-1".to_string())
    }

    #[test]
    fn attention_kind_maps_correctly_to_notification_kind() {
        // Table-driven check of every AttentionKind → NotificationKind
        // projection.  Documenting the M11 wire contract: the AMPA-only
        // intents collapse onto `AutomationAttention` so existing
        // catch-all routes match them.
        use AttentionKind::*;
        use NotificationKind as N;
        let cases = [
            (TwoFactor, N::AutomationTwoFactor),
            (Captcha, N::AutomationCaptcha),
            (LoginExpired, N::AutomationLoginExpired),
            (Attention, N::AutomationAttention),
            (AccountFlagged, N::AutomationAttention),
            (TosPrompt, N::AutomationAttention),
        ];
        for (kind, expected) in cases {
            assert_eq!(
                kind.to_notification_kind(),
                expected,
                "{kind:?} → {expected:?} regression",
            );
        }
    }

    #[test]
    fn attention_kind_extras_str_is_stable() {
        // The extras-side discriminator preserves the original
        // `AttentionKind` so downstream UIs can re-discriminate AMPA
        // intents from the catch-all.  Kept stable across milestones —
        // changing any of these is a wire-format break.
        assert_eq!(AttentionKind::TwoFactor.as_extras_str(), "two_factor");
        assert_eq!(AttentionKind::Captcha.as_extras_str(), "captcha");
        assert_eq!(AttentionKind::LoginExpired.as_extras_str(), "login_expired");
        assert_eq!(AttentionKind::Attention.as_extras_str(), "attention");
        assert_eq!(
            AttentionKind::AccountFlagged.as_extras_str(),
            "account_flagged"
        );
        assert_eq!(AttentionKind::TosPrompt.as_extras_str(), "tos_prompt");
    }

    #[test]
    fn build_new_notification_populates_source_kind_and_extras() {
        let opts = sample_opts();
        let recipient = sample_recipient();
        let body = build_new_notification(&recipient, &opts);
        assert_eq!(body.kind, NotificationKind::AutomationTwoFactor);
        assert_eq!(body.urgency, Urgency::High);
        match &body.source {
            NotificationSource::Automation { session_id, script } => {
                assert_eq!(session_id, "ah-browser:run-1");
                assert_eq!(script, "scripts/login.js");
            }
            other => panic!("expected Automation source, got {other:?}"),
        }
        // extras: attention_kind + visual_handoff_url both populated.
        let extras = &body.payload.extras;
        assert_eq!(
            extras.get("attention_kind").and_then(|v| v.as_str()),
            Some("two_factor"),
        );
        assert_eq!(
            extras.get("visual_handoff_url").and_then(|v| v.as_str()),
            Some("https://host.example/screencast/abc"),
        );
        // No expires_at when expires_in_secs is None.
        assert!(body.expires_at.is_none());
        assert!(body.expect_response);
    }

    #[test]
    fn build_new_notification_omits_visual_handoff_when_absent() {
        let mut opts = sample_opts();
        opts.visual_handoff_url = None;
        let body = build_new_notification(&sample_recipient(), &opts);
        let extras = &body.payload.extras;
        assert_eq!(
            extras.get("attention_kind").and_then(|v| v.as_str()),
            Some("two_factor"),
        );
        // No visual_handoff_url key — sinks see a clean extras object.
        assert!(extras.get("visual_handoff_url").is_none());
    }

    #[test]
    fn build_new_notification_sets_expires_at_when_secs_supplied() {
        let mut opts = sample_opts();
        opts.expires_in_secs = Some(30);
        let before = Utc::now();
        let body = build_new_notification(&sample_recipient(), &opts);
        let after = Utc::now();
        let exp = body.expires_at.expect("expires_at populated");
        // The expires_at must be `now + 30s`, computed at body-build
        // time.  Allow a small window for the wall clock cost.
        let min_exp = before + chrono::Duration::seconds(30);
        let max_exp = after + chrono::Duration::seconds(31);
        assert!(exp >= min_exp, "expires_at {exp} < min {min_exp}");
        assert!(exp <= max_exp, "expires_at {exp} > max {max_exp}");
    }

    #[tokio::test]
    async fn request_human_attention_publishes_correct_kind() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let opts = sample_opts();
        let _ = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
        )
        .await
        .expect("request");
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1, "exactly one publish");
        let body = &recorded[0];
        assert_eq!(body.kind, NotificationKind::AutomationTwoFactor);
        assert!(matches!(body.source, NotificationSource::Automation { .. }));
        assert_eq!(body.source.kind_str(), "automation");
        assert_eq!(body.source.ref_str().as_deref(), Some("ah-browser:run-1"));
    }

    #[tokio::test]
    async fn request_human_attention_with_expect_response_returns_response_payload() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Text {
            value: "123456".to_string(),
        }));
        let opts = sample_opts();
        let out = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
        )
        .await
        .expect("request");
        assert_eq!(
            out,
            Some(ResponsePayload::Text {
                value: "123456".to_string()
            }),
        );
    }

    #[tokio::test]
    async fn request_human_attention_without_expect_response_returns_ok_none() {
        let router = MockNotificationRouter::new(None);
        let mut opts = sample_opts();
        opts.expect_response = false;
        let out = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
        )
        .await
        .expect("request");
        assert_eq!(out, None);
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1);
        assert!(!recorded[0].expect_response);
    }

    #[tokio::test(start_paused = true)]
    async fn request_human_attention_timeout() {
        // Hand the bridge a mock router that never resolves +
        // wrap the call in `tokio::time::timeout` since the mock
        // never returns Err(Timeout) on its own — production routers
        // bound the wait via `publish_and_await`'s internal
        // timeout, but the mock blocks forever to exercise the
        // bridge's externally-bounded timeout path.
        let router = MockNotificationRouter::new(None);
        let mut opts = sample_opts();
        opts.expect_response = true;
        opts.expires_in_secs = Some(1);
        let fut = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
        );
        let res = tokio::time::timeout(Duration::from_secs(2), fut).await;
        // The outer timeout fires (since the mock blocks forever) —
        // not the bridge's RouterError::Timeout.  The point of this
        // test is to lock in that the bridge waits, not that the
        // mock fakes a timeout.  A separate integration test with
        // `BasicNotificationRouter` verifies the
        // `RouterError::Timeout` mapping end-to-end.
        assert!(res.is_err(), "bridge did not block on the await");
    }

    #[tokio::test]
    async fn request_human_attention_visual_handoff_url_in_extras() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let opts = sample_opts();
        let _ = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
        )
        .await
        .expect("request");
        let recorded = router.recorded();
        let body = &recorded[0];
        let url = body
            .payload
            .extras
            .get("visual_handoff_url")
            .and_then(|v| v.as_str())
            .expect("visual_handoff_url present");
        assert_eq!(url, "https://host.example/screencast/abc");
        let kind = body
            .payload
            .extras
            .get("attention_kind")
            .and_then(|v| v.as_str())
            .expect("attention_kind present");
        assert_eq!(kind, "two_factor");
    }

    #[tokio::test]
    async fn request_human_attention_pauses_and_resumes_ttl_on_success() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let guard = CountingTtlGuard::default();
        let _ = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            sample_opts(),
            Some(&guard),
        )
        .await
        .expect("request");
        assert_eq!(guard.pauses(), 1, "pause fired exactly once");
        assert_eq!(guard.resumes(), 1, "resume fired exactly once");
    }

    #[tokio::test]
    async fn request_human_attention_resumes_ttl_on_fire_and_forget() {
        let router = MockNotificationRouter::new(None);
        let mut opts = sample_opts();
        opts.expect_response = false;
        let guard = CountingTtlGuard::default();
        let _ = request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            Some(&guard),
        )
        .await
        .expect("request");
        // Even though no await happened (fire-and-forget), the bridge
        // still walks the pause/resume cycle so callers don't have to
        // special-case the resume.
        assert_eq!(guard.pauses(), 1);
        assert_eq!(guard.resumes(), 1);
    }

    /// Touch the `Acknowledge` re-export so the response payload doesn't
    /// drift out of sync with the awaiter regression suite.  Also
    /// confirms the `RouterError::Cancelled` variant is reachable from
    /// the mock (defensive: tests that expect a specific variant should
    /// fail loudly if the variant is removed in a refactor).
    #[tokio::test]
    async fn mock_router_cancellation_is_observable() {
        let _ = AwaitOutcome::Cancelled(AwaitCancellation::Expired);
        let reg = PendingAwaitRegistry::new();
        assert_eq!(reg.len(), 0);
    }

    // ---- Computer-Use M9: desktop wrapper tests -----------------------

    /// Mock resolver that returns a canned URL — exercises the
    /// [`DesktopHandoffUrlResolver`] code path when the caller didn't
    /// supply `visual_handoff_url` explicitly.
    struct StaticHandoffResolver(Option<String>);

    impl DesktopHandoffUrlResolver for StaticHandoffResolver {
        fn visual_handoff_url(&self) -> Option<String> {
            self.0.clone()
        }
    }

    fn desktop_sample_opts() -> DesktopAttentionOpts {
        DesktopAttentionOpts {
            session_id: "ah-desktop:run-7".to_string(),
            script: "scripts/login-imessage.js".to_string(),
            kind: AttentionKind::TwoFactor,
            title: "iMessage 2FA code".to_string(),
            body: Some("Sent to your trusted device".to_string()),
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: true,
            response_schema: None,
            expires_in_secs: Some(120),
            visual_handoff_url: None,
        }
    }

    /// `test_desktop_request_human_attention_publishes_notification`
    /// (M9 verification): the wrapper publishes a notification carrying
    /// `NotificationSource::Automation` with the expected session_id /
    /// script audit fields, the correct
    /// [`NotificationKind::AutomationTwoFactor`] kind, and the
    /// `visual_handoff_url` populated via the resolver.
    #[tokio::test]
    async fn test_desktop_request_human_attention_publishes_notification() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Text {
            value: "456789".to_string(),
        }));
        let resolver =
            StaticHandoffResolver(Some("https://host.example/rustdesk/sess-xyz".to_string()));
        let out = desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            desktop_sample_opts(),
            Some(&resolver),
            None,
        )
        .await
        .expect("desktop request_human_attention");

        // Response surfaces through the wrapper unchanged.
        assert_eq!(
            out,
            Some(ResponsePayload::Text {
                value: "456789".to_string()
            }),
        );

        // The underlying NewNotification carries the right kind /
        // source / extras for an inbox client to render.
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1);
        let body = &recorded[0];
        assert_eq!(body.kind, NotificationKind::AutomationTwoFactor);
        assert_eq!(body.urgency, Urgency::High);
        match &body.source {
            NotificationSource::Automation { session_id, script } => {
                assert_eq!(session_id, "ah-desktop:run-7");
                assert_eq!(script, "scripts/login-imessage.js");
            }
            other => panic!("expected Automation source, got {other:?}"),
        }
        assert!(body.expect_response);
        let extras = &body.payload.extras;
        assert_eq!(
            extras.get("attention_kind").and_then(|v| v.as_str()),
            Some("two_factor"),
        );
        assert_eq!(
            extras.get("visual_handoff_url").and_then(|v| v.as_str()),
            Some("https://host.example/rustdesk/sess-xyz"),
        );
        // expires_at was carried through (120s window).
        assert!(body.expires_at.is_some());
    }

    /// The caller's explicit `visual_handoff_url` takes precedence over
    /// the resolver. Lets desktop scripts pin a specific viewer URL
    /// (e.g. a VNC fallback) even when a RustDesk session is running.
    #[tokio::test]
    async fn desktop_wrapper_caller_url_overrides_resolver() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let resolver =
            StaticHandoffResolver(Some("https://host.example/rustdesk/sess-xyz".to_string()));
        let mut opts = desktop_sample_opts();
        opts.visual_handoff_url = Some("vnc://127.0.0.1:5901".to_string());
        let _ = desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            Some(&resolver),
            None,
        )
        .await
        .expect("desktop request_human_attention");
        let recorded = router.recorded();
        let body = &recorded[0];
        let url = body
            .payload
            .extras
            .get("visual_handoff_url")
            .and_then(|v| v.as_str())
            .expect("visual_handoff_url present");
        assert_eq!(url, "vnc://127.0.0.1:5901");
    }

    /// When the desktop runtime has no active remote-view session, the
    /// resolver yields `None`; the wrapper then omits the
    /// `visual_handoff_url` extras key entirely (sinks see a clean
    /// extras object).
    #[tokio::test]
    async fn desktop_wrapper_omits_url_when_resolver_returns_none() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let resolver = StaticHandoffResolver(None);
        let _ = desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            desktop_sample_opts(),
            Some(&resolver),
            None,
        )
        .await
        .expect("desktop request_human_attention");
        let recorded = router.recorded();
        let body = &recorded[0];
        assert!(
            body.payload.extras.get("visual_handoff_url").is_none(),
            "visual_handoff_url omitted when neither caller nor resolver supplies one",
        );
    }

    /// `test_desktop_request_human_attention_session_pause` (M9
    /// verification): when a [`SessionTtlGuard`] is threaded in, the
    /// desktop wrapper inherits the pause/resume cycle from
    /// [`request_human_attention`] — the resume fires symmetrically on
    /// every exit path.
    #[tokio::test]
    async fn test_desktop_request_human_attention_session_pause() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let guard = CountingTtlGuard::default();
        let _ = desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            desktop_sample_opts(),
            None,
            Some(&guard),
        )
        .await
        .expect("desktop request_human_attention");
        assert_eq!(guard.pauses(), 1, "pause fired once");
        assert_eq!(guard.resumes(), 1, "resume fired once");
    }

    /// Fire-and-forget path on the desktop wrapper: still walks the
    /// TTL pause/resume cycle so callers don't have to special-case
    /// the resume on `expect_response == false`.
    #[tokio::test]
    async fn desktop_wrapper_fire_and_forget_returns_ok_none() {
        let router = MockNotificationRouter::new(None);
        let mut opts = desktop_sample_opts();
        opts.expect_response = false;
        let guard = CountingTtlGuard::default();
        let out = desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            None,
            Some(&guard),
        )
        .await
        .expect("desktop request_human_attention");
        assert_eq!(out, None);
        assert_eq!(guard.pauses(), 1);
        assert_eq!(guard.resumes(), 1);
        let recorded = router.recorded();
        assert!(!recorded[0].expect_response);
    }

    // ---- AMPA v1.1 E.3: AMPA adapter-side bridge tests ---------------

    fn ampa_sample_opts() -> AmpaAttentionOpts {
        AmpaAttentionOpts {
            install_id: "test-install".to_string(),
            adapter: "test-adapter".to_string(),
            kind: AttentionKind::TwoFactor,
            title: "Twitter 2FA code".to_string(),
            body: Some("Enter the code sent to your trusted device".to_string()),
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: true,
            response_schema: None,
            expires_in_secs: Some(120),
            visual_handoff_url: None,
        }
    }

    #[test]
    fn ampa_attention_kind_maps_account_flagged_to_ampa_account_flagged() {
        // AccountFlagged is the only AttentionKind that promotes to a
        // distinct AMPA kind — it may affect platform standing
        // (shadow-ban, content review) so operators may route it
        // through escalated sinks separately from the inbox bucket.
        assert_eq!(
            AttentionKind::AccountFlagged.to_ampa_notification_kind(),
            NotificationKind::AmpaAccountFlagged,
        );
    }

    #[test]
    fn ampa_attention_kind_maps_other_to_ampa_attention() {
        // Every other AttentionKind variant collapses onto the catch-
        // all AmpaAttention; the original discriminator is preserved
        // in `payload.extras.attention_kind` so downstream UIs can
        // re-discriminate.
        use AttentionKind::*;
        for k in [TwoFactor, Captcha, LoginExpired, Attention, TosPrompt] {
            assert_eq!(
                k.to_ampa_notification_kind(),
                NotificationKind::AmpaAttention,
                "{k:?} should map to AmpaAttention",
            );
        }
    }

    #[tokio::test]
    async fn ampa_request_human_attention_publishes_correct_source() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let _ = ampa_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            ampa_sample_opts(),
        )
        .await
        .expect("ampa_request_human_attention");
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1, "exactly one publish");
        let body = &recorded[0];
        match &body.source {
            NotificationSource::AmpaAdapter {
                install_id,
                adapter,
            } => {
                assert_eq!(install_id, "test-install");
                assert_eq!(adapter, "test-adapter");
            }
            other => panic!("expected AmpaAdapter source, got {other:?}"),
        }
        assert_eq!(body.source.kind_str(), "ampa_adapter");
        assert_eq!(body.source.ref_str().as_deref(), Some("test-install"));
        // TwoFactor → AmpaAttention (collapse path).
        assert_eq!(body.kind, NotificationKind::AmpaAttention);
    }

    #[tokio::test]
    async fn ampa_request_human_attention_preserves_original_attention_kind_in_extras() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let mut opts = ampa_sample_opts();
        opts.kind = AttentionKind::Captcha;
        let _ =
            ampa_request_human_attention(&router, sample_recipient(), "tenant-A".to_string(), opts)
                .await
                .expect("ampa_request_human_attention");
        let recorded = router.recorded();
        let body = &recorded[0];
        // The router-level kind collapses to AmpaAttention but the
        // extras preserve the original discriminator.
        assert_eq!(body.kind, NotificationKind::AmpaAttention);
        let kind = body
            .payload
            .extras
            .get("attention_kind")
            .and_then(|v| v.as_str())
            .expect("attention_kind present");
        assert_eq!(kind, "captcha");
    }

    #[tokio::test]
    async fn ampa_request_human_attention_with_visual_handoff_url() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let mut opts = ampa_sample_opts();
        opts.visual_handoff_url =
            Some("https://host.example/screencast/ampa-install-xyz".to_string());
        let _ =
            ampa_request_human_attention(&router, sample_recipient(), "tenant-A".to_string(), opts)
                .await
                .expect("ampa_request_human_attention");
        let recorded = router.recorded();
        let body = &recorded[0];
        let url = body
            .payload
            .extras
            .get("visual_handoff_url")
            .and_then(|v| v.as_str())
            .expect("visual_handoff_url present");
        assert_eq!(url, "https://host.example/screencast/ampa-install-xyz");
    }

    #[tokio::test]
    async fn ampa_request_human_attention_with_expect_response_returns_response() {
        let router = MockNotificationRouter::new(Some(ResponsePayload::Text {
            value: "654321".to_string(),
        }));
        let out = ampa_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            ampa_sample_opts(),
        )
        .await
        .expect("ampa_request_human_attention");
        assert_eq!(
            out,
            Some(ResponsePayload::Text {
                value: "654321".to_string()
            }),
        );
    }

    #[tokio::test]
    async fn ampa_request_human_attention_without_expect_response_returns_ok_none() {
        let router = MockNotificationRouter::new(None);
        let mut opts = ampa_sample_opts();
        opts.expect_response = false;
        let out =
            ampa_request_human_attention(&router, sample_recipient(), "tenant-A".to_string(), opts)
                .await
                .expect("ampa_request_human_attention");
        assert_eq!(out, None);
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1);
        assert!(!recorded[0].expect_response);
    }

    #[tokio::test]
    async fn ampa_request_human_attention_account_flagged_routes_to_distinct_kind() {
        // End-to-end check that AttentionKind::AccountFlagged surfaces
        // as NotificationKind::AmpaAccountFlagged at the router boundary
        // (not the AmpaAttention bucket every other variant collapses
        // to).  Operators rely on this split to route account-standing
        // alerts through escalated sinks.
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        let mut opts = ampa_sample_opts();
        opts.kind = AttentionKind::AccountFlagged;
        let _ =
            ampa_request_human_attention(&router, sample_recipient(), "tenant-A".to_string(), opts)
                .await
                .expect("ampa_request_human_attention");
        let recorded = router.recorded();
        let body = &recorded[0];
        assert_eq!(body.kind, NotificationKind::AmpaAccountFlagged);
        let kind = body
            .payload
            .extras
            .get("attention_kind")
            .and_then(|v| v.as_str())
            .expect("attention_kind present");
        assert_eq!(kind, "account_flagged");
    }

    fn ampa_rate_limit_sample_opts() -> AmpaRateLimitOpts {
        AmpaRateLimitOpts {
            install_id: "test-install".to_string(),
            adapter: "test-adapter".to_string(),
            title: "Twitter API rate limit reached".to_string(),
            body: Some("Quota exhausted; retry after 15 minutes.".to_string()),
            urgency: Urgency::Medium,
            current_rate_limited_until: None,
        }
    }

    #[tokio::test]
    async fn ampa_publish_rate_limit_emits_ampa_rate_limit_kind() {
        let router = MockNotificationRouter::new(None);
        ampa_publish_rate_limit(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            ampa_rate_limit_sample_opts(),
        )
        .await
        .expect("ampa_publish_rate_limit");
        let recorded = router.recorded();
        assert_eq!(recorded.len(), 1, "exactly one publish");
        let body = &recorded[0];
        assert_eq!(body.kind, NotificationKind::AmpaRateLimit);
        assert_eq!(body.urgency, Urgency::Medium);
        assert!(
            !body.expect_response,
            "rate-limit notifications are fire-and-forget",
        );
        match &body.source {
            NotificationSource::AmpaAdapter {
                install_id,
                adapter,
            } => {
                assert_eq!(install_id, "test-install");
                assert_eq!(adapter, "test-adapter");
            }
            other => panic!("expected AmpaAdapter source, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn ampa_publish_rate_limit_includes_rate_limited_until_in_extras() {
        let router = MockNotificationRouter::new(None);
        let until = chrono::Utc::now() + chrono::Duration::minutes(15);
        let mut opts = ampa_rate_limit_sample_opts();
        opts.current_rate_limited_until = Some(until);
        ampa_publish_rate_limit(&router, sample_recipient(), "tenant-A".to_string(), opts)
            .await
            .expect("ampa_publish_rate_limit");
        let recorded = router.recorded();
        let body = &recorded[0];
        let raw = body
            .payload
            .extras
            .get("current_rate_limited_until")
            .and_then(|v| v.as_str())
            .expect("current_rate_limited_until present");
        let parsed = chrono::DateTime::parse_from_rfc3339(raw)
            .expect("RFC 3339 timestamp")
            .with_timezone(&chrono::Utc);
        // Round-trip through RFC 3339 may lose sub-second precision —
        // allow a 1ms window.
        let diff = (parsed - until).num_milliseconds().abs();
        assert!(diff <= 1, "round-trip diff {diff}ms > 1ms");
    }

    #[test]
    fn build_ampa_new_notification_populates_source_kind_and_extras() {
        let opts = ampa_sample_opts();
        let body = build_ampa_new_notification(&sample_recipient(), &opts);
        // TwoFactor collapses to AmpaAttention; extras preserve the
        // discriminator.
        assert_eq!(body.kind, NotificationKind::AmpaAttention);
        assert_eq!(body.urgency, Urgency::High);
        match &body.source {
            NotificationSource::AmpaAdapter {
                install_id,
                adapter,
            } => {
                assert_eq!(install_id, "test-install");
                assert_eq!(adapter, "test-adapter");
            }
            other => panic!("expected AmpaAdapter source, got {other:?}"),
        }
        assert_eq!(
            body.payload.extras.get("attention_kind").and_then(|v| v.as_str()),
            Some("two_factor"),
        );
        // expires_at populated when expires_in_secs is Some.
        assert!(body.expires_at.is_some());
        assert!(body.expect_response);
    }

    // ---- The handoff URL is a bearer secret --------------------------------
    //
    // Whoever holds a handoff URL drives the live browser or desktop session
    // behind it. Wherever the AMPA bridge or the desktop wrapper publishes
    // one, it travels in the person-answered secret channel
    // (`crate::person_answer`): the request is person-answered, the URL sits
    // in the one extras slot that the person's inbox delivery keeps and every
    // other sink and read gets redacted, and nothing else in the request names
    // it. `tests/request_attention_handoff_secret.rs` drives the same requests
    // through the real router, sinks, REST reads and logs.

    /// A fresh handoff URL and its token (the last path segment, which opens
    /// the session).
    fn fresh_handoff_url() -> (String, String) {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        (format!("https://host.example/screencast/{token}"), token)
    }

    /// Every sink a request can be delivered to besides the person's inbox:
    /// the built-in ones and a third-party pager.
    const NON_PERSON_SINK_IDS: [&str; 8] = [
        crate::CHAT_SESSION_SINK_ID,
        crate::AGENT_SESSION_SINK_ID,
        crate::EMAIL_SINK_ID,
        crate::SMS_SINK_ID,
        crate::WEBHOOK_SINK_ID,
        crate::PUSH_SINK_ID,
        crate::SCREEN_SINK_ID,
        "ext.acme.pager",
    ];

    /// Assert that `body`, a request published with handoff `url` (whose token
    /// is `token`), carries it only in the person-answered secret channel: the
    /// request is person-answered; outside the secret slot nothing in it names
    /// the URL; a read without the person's credential and every sink but the
    /// inbox get it without the URL; the person's inbox delivery keeps it (the
    /// control).
    fn assert_url_only_in_the_secret_channel(body: &NewNotification, url: &str, token: &str) {
        use crate::person_answer::{
            VISUAL_HANDOFF_URL_EXTRAS_KEY, notification_for_sink, redact_person_only_extras,
            requires_person_answer,
        };
        let names_it = |notification: &Notification| {
            let text = serde_json::to_string(notification).expect("serialize");
            text.contains(url) || text.contains(token)
        };
        let notification = MockNotificationRouter::into_notification(body);
        assert!(
            requires_person_answer(&notification),
            "a request carrying a handoff URL must be person-answered: {}",
            body.payload.extras
        );

        let mut outside_the_slot = notification.clone();
        if let Some(extras) = outside_the_slot.payload.extras.as_object_mut() {
            extras.remove(VISUAL_HANDOFF_URL_EXTRAS_KEY);
        }
        assert!(
            !names_it(&outside_the_slot),
            "only the secret slot may name the handoff URL"
        );

        let mut read_by_others = notification.clone();
        redact_person_only_extras(&mut read_by_others);
        assert!(
            !names_it(&read_by_others),
            "a read without the person's credential returns the handoff URL"
        );

        for sink_id in NON_PERSON_SINK_IDS {
            assert!(
                !names_it(&notification_for_sink(&notification, sink_id)),
                "sink {sink_id} would be handed the handoff URL"
            );
        }

        let inbox = notification_for_sink(&notification, crate::WEBUI_INBOX_SINK_ID);
        assert_eq!(
            inbox.payload.extras.get(VISUAL_HANDOFF_URL_EXTRAS_KEY).and_then(|v| v.as_str()),
            Some(url),
            "control: the person's inbox delivery keeps the handoff URL"
        );
    }

    /// `build_ampa_new_notification`, for every attention kind (so for
    /// `AmpaAttention` and for `AmpaAccountFlagged`): the handoff URL travels
    /// only in the person-answered secret channel. Without a URL (or with an
    /// empty one, which opens nothing) the request has no secret: it stays an
    /// ordinary request, with no URL key at all.
    #[test]
    fn ampa_builder_carries_the_handoff_url_only_in_the_person_answered_secret_channel() {
        use AttentionKind::*;
        for kind in [
            TwoFactor,
            Captcha,
            LoginExpired,
            Attention,
            AccountFlagged,
            TosPrompt,
        ] {
            let (url, token) = fresh_handoff_url();
            let mut opts = ampa_sample_opts();
            opts.kind = kind;
            opts.visual_handoff_url = Some(url.clone());
            let body = build_ampa_new_notification(&sample_recipient(), &opts);
            assert_eq!(body.kind, kind.to_ampa_notification_kind());
            assert_url_only_in_the_secret_channel(&body, &url, &token);
        }

        for absent in [None, Some(String::new())] {
            let mut opts = ampa_sample_opts();
            opts.visual_handoff_url = absent.clone();
            let body = build_ampa_new_notification(&sample_recipient(), &opts);
            let notification = MockNotificationRouter::into_notification(&body);
            assert!(
                !crate::person_answer::requires_person_answer(&notification),
                "{absent:?}: no secret, so an ordinary request"
            );
            assert!(
                body.payload.extras.get("visual_handoff_url").is_none(),
                "{absent:?}: no handoff URL key"
            );
        }
    }

    /// `ampa_request_human_attention` hands the router the `AmpaAttention`
    /// and `AmpaAccountFlagged` requests with their handoff URL only in the
    /// person-answered secret channel.
    #[tokio::test]
    async fn ampa_bridge_publishes_the_handoff_url_only_in_the_person_answered_secret_channel() {
        for kind in [AttentionKind::TwoFactor, AttentionKind::AccountFlagged] {
            let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
            let (url, token) = fresh_handoff_url();
            let mut opts = ampa_sample_opts();
            opts.kind = kind;
            opts.visual_handoff_url = Some(url.clone());
            ampa_request_human_attention(&router, sample_recipient(), "tenant-A".to_string(), opts)
                .await
                .expect("ampa_request_human_attention");
            let recorded = router.recorded();
            assert_eq!(recorded.len(), 1, "exactly one publish");
            assert_eq!(recorded[0].kind, kind.to_ampa_notification_kind());
            assert_url_only_in_the_secret_channel(&recorded[0], &url, &token);
        }
    }

    /// The desktop wrapper hands the router its handoff URL (the resolver's,
    /// or the caller's over it) only in the person-answered secret channel;
    /// without one (or with an empty one, from the resolver or the caller,
    /// which opens nothing and could bind no answer) the request stays
    /// ordinary, with no URL key at all.
    #[tokio::test]
    async fn desktop_wrapper_publishes_the_handoff_url_only_in_the_person_answered_secret_channel()
    {
        let (resolved, resolved_token) = fresh_handoff_url();
        let resolver = StaticHandoffResolver(Some(resolved.clone()));
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            desktop_sample_opts(),
            Some(&resolver),
            None,
        )
        .await
        .expect("desktop request_human_attention");
        assert_url_only_in_the_secret_channel(&router.recorded()[0], &resolved, &resolved_token);

        let (supplied, supplied_token) = fresh_handoff_url();
        let mut opts = desktop_sample_opts();
        opts.visual_handoff_url = Some(supplied.clone());
        let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
        desktop_request_human_attention(
            &router,
            sample_recipient(),
            "tenant-A".to_string(),
            opts,
            Some(&resolver),
            None,
        )
        .await
        .expect("desktop request_human_attention");
        assert_url_only_in_the_secret_channel(&router.recorded()[0], &supplied, &supplied_token);

        // (caller's URL, resolver's URL): none, or only empty ones.
        for (supplied, resolved) in [
            (None, None),
            (None, Some(String::new())),
            (Some(String::new()), None),
        ] {
            let mut opts = desktop_sample_opts();
            opts.visual_handoff_url = supplied.clone();
            let router = MockNotificationRouter::new(Some(ResponsePayload::Acknowledge));
            desktop_request_human_attention(
                &router,
                sample_recipient(),
                "tenant-A".to_string(),
                opts,
                Some(&StaticHandoffResolver(resolved.clone())),
                None,
            )
            .await
            .expect("desktop request_human_attention");
            let recorded = router.recorded();
            let body = &recorded[0];
            let notification = MockNotificationRouter::into_notification(body);
            assert!(
                !crate::person_answer::requires_person_answer(&notification),
                "caller {supplied:?}, resolver {resolved:?}: no secret, so an ordinary request"
            );
            assert!(
                body.payload.extras.get("visual_handoff_url").is_none(),
                "caller {supplied:?}, resolver {resolved:?}: no handoff URL key"
            );
        }
    }
}
