// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDK for AMPA UI-automation adapters — **Phase E.4** of AMPA v1.1.
//!
//! An AMPA adapter binary that drives `ah browser` or `ah desktop` uses
//! this crate to:
//!
//! 1. Speak AMPA stream-protocol (stdio JSON-RPC) to the host (the
//!    transport layer is the adapter's responsibility; the SDK is the
//!    glue between the adapter's translation logic and the primitive).
//! 2. Bind to an `ah browser` / `ah desktop` session via the AH process
//!    API (modeled by the [`Primitive`] trait).
//! 3. Translate DOM mutations or accessibility events into AMPA inbound
//!    notifications.
//! 4. Translate AMPA outbound requests into UI actions (via the
//!    human-cadence primitives shared with `ah-automation-pacing`).
//! 5. Emit human-attention requests through `ah-notification-routing`'s
//!    [`ampa_request_human_attention`] bridge (E.3) — gated by the
//!    manifest's `may_request_human_attention` flag.
//! 6. Manage `correlation_id`s for adapter→host→adapter response
//!    routing (see [`PendingCorrelations`]).
//!
//! # SDK scope vs. runtime gap
//!
//! The SDK is the **contract** for external-process AMPA adapters.  It
//! ships ahead of the live `ah browser` / `ah desktop` RPC surfaces:
//! M1–M3 of AH-Browser are scheduled to materialize the Electron host
//! and the Playwright bindings; the desktop runtime gains its own RPC
//! surface as part of the Computer-Use work.  Until those land, the
//! [`BrowserPrimitive`] and [`DesktopPrimitive`] implementations are
//! **honest stubs**: every method returns
//! [`PrimitiveError::NotAvailable`] with a descriptive message so
//! adapter authors building against the SDK get a deterministic,
//! diagnosable error rather than a panic.  The SDK's **public surface
//! is stable** — when the runtime materializes the stubs become real
//! subprocess-RPC clients; no contract changes.
//!
//! # Manifest enforcement
//!
//! The SDK's [`UiAdapter::request_human_attention`] wrapper inspects the
//! adapter's [`AdapterManifest::capabilities.may_request_human_attention`]
//! flag **before** delegating to the bridge.  Adapters that did not
//! declare the capability cannot publish stray human-attention
//! notifications: the wrapper returns
//! [`SdkError::ManifestForbidsHumanAttention`] and the underlying
//! router is never consulted.  This matches the spec contract in
//! `specs/Agent-Messaging-and-Presence-Adapters.md` § 7.1:
//! "Adapters that set `may_request_human_attention = false` MUST NOT
//! send the notification; the host's notification router treats stray
//! emissions as a protocol error."
//!
//! # Composition with `ah-notification-routing`
//!
//! `ah-notification-routing` is reused verbatim — the SDK does not
//! re-implement the router or the publish/await machinery.  Adapter
//! authors construct any [`NotificationRouter`] implementation they
//! like (the canonical choice is the in-tree
//! [`ah_notification_routing::BasicNotificationRouter`] backed by an
//! SQLite store + the WebUI inbox sink); the SDK threads the call
//! through.  Tests in `tests/sdk_integration.rs` exercise this path end
//! to end against a real router.
//!
//! # Companion to `ah-automation-pacing`
//!
//! Typing cadence + send-window primitives live in
//! [`ah_automation_pacing`].  The SDK exposes thin wrappers
//! ([`UiAdapter::wait_for_natural_send_window`],
//! [`default_typing_cadence_for_manifest`]) that pick sensible defaults
//! from the manifest's [`ExpectedVolume`] hint.  Adapter authors who
//! want explicit control can call the underlying primitives directly.
//!
//! ```
//! use ah_ampa_ui_adapter_sdk::{
//!     UiAdapterBuilder, BuildError, allows_human_attention,
//!     default_typing_cadence_for_manifest,
//! };
//! use ah_ampa_manifest::AdapterManifest;
//!
//! # fn example(manifest: AdapterManifest) -> Result<(), BuildError> {
//! let adapter = UiAdapterBuilder::new()
//!     .with_install("install-42".to_string(), "mastodon".to_string())
//!     .with_manifest(manifest.clone())
//!     .build_browser()?;
//!
//! // SDK helpers project manifest fields onto runtime defaults.
//! let _allows = allows_human_attention(&manifest);
//! let _cadence = default_typing_cadence_for_manifest(&manifest);
//! drop(adapter);
//! # Ok(()) }
//! ```

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{Mutex, oneshot};

pub use ah_ampa_manifest::{AdapterClass, AdapterManifest, ExpectedVolume, RequiredFeature};
pub use ah_automation_pacing::pacing::{ActiveWindow, Density, SendWindowScheduler};
pub use ah_automation_pacing::typing::{
    Preset as TypingPreset, TypingCadence as TypingCadenceOpts,
};
pub use ah_notification_routing::{
    AmpaAttentionOpts, NotificationRecipient, NotificationRouter, ResponsePayload, RouterError,
    ampa_request_human_attention,
};
pub use rand::Rng;

// ---------------------------------------------------------------------------
// Primitive trait + stubs
// ---------------------------------------------------------------------------

/// Errors a [`Primitive`] action can produce.
#[derive(Debug, thiserror::Error)]
pub enum PrimitiveError {
    /// The primitive's RPC surface is not yet wired up in this build of
    /// the SDK.  Returned by the [`BrowserPrimitive`] / [`DesktopPrimitive`]
    /// stubs until AH-Browser M1–M3 (Electron host + Playwright bindings)
    /// and the Computer-Use desktop RPC surface materialize.  The error
    /// payload names which side of the runtime is missing so adapter
    /// authors can correlate the gap with the milestone tracker.
    #[error("primitive not available: {0}")]
    NotAvailable(String),
    /// Transient failure that the adapter MAY retry (network blip,
    /// primitive temporarily unresponsive).  The SDK does not retry —
    /// retry policy lives in the adapter so it can compose with
    /// upstream rate-limit signals.
    #[error("primitive transient error: {0}")]
    Transient(String),
    /// Permanent failure that the adapter MUST surface to the host
    /// (selector no longer matches, primitive crashed, ToS prompt
    /// blocks the action).  Distinguished from [`Self::Transient`] so
    /// the adapter can decide whether to escalate via
    /// `inbound/human_attention` or fail the outbound request.
    #[error("primitive permanent error: {0}")]
    Permanent(String),
}

/// Cross-process RPC contract the SDK uses to drive an `ah browser` or
/// `ah desktop` session.
///
/// Concrete implementations:
///
/// * [`BrowserPrimitive`] — binds to an `ah browser` session
///   (Electron + Playwright host).  Stub until AH-Browser M1–M3.
/// * [`DesktopPrimitive`] — binds to an `ah desktop` session
///   (Electron + Appium + AT-SPI / NSAccessibility / UI Automation).
///   Stub until the desktop runtime gains a stable RPC surface.
///
/// Adapter authors who want to unit-test their adapter logic without a
/// live primitive can write their own [`Primitive`] impl (e.g. one that
/// records every call into a `Vec` for later assertion); the trait's
/// methods are intentionally narrow so the mock surface stays small.
#[async_trait]
pub trait Primitive: Send + Sync {
    /// Navigate the primitive to the given URL (browser) or focus the
    /// app at the given identifier (desktop interprets `url` as an app
    /// scheme — e.g. `messages://`).
    async fn navigate(&self, url: &str) -> Result<(), PrimitiveError>;

    /// Type `text` into the element matched by `locator` using the
    /// supplied [`TypingCadenceOpts`].  The locator format is
    /// primitive-specific (CSS selector for `BrowserPrimitive`,
    /// accessibility-path string for `DesktopPrimitive`).
    async fn type_with_cadence(
        &self,
        locator: &str,
        text: &str,
        opts: &TypingCadenceOpts,
    ) -> Result<(), PrimitiveError>;

    /// Click the element matched by `locator` using a human-like mouse
    /// motion sampled from the [`MouseMotionOpts`] preset.
    async fn click_with_motion(
        &self,
        locator: &str,
        opts: &MouseMotionOpts,
    ) -> Result<(), PrimitiveError>;

    /// Evaluate a JavaScript expression (browser) or accessibility
    /// query (desktop) and return the parsed JSON result.
    async fn evaluate_json(&self, script: &str) -> Result<serde_json::Value, PrimitiveError>;

    /// Capture a screenshot of the primitive's current viewport.
    async fn screenshot(&self) -> Result<Vec<u8>, PrimitiveError>;
}

/// Caller-supplied options for [`Primitive::click_with_motion`].
///
/// Today the SDK only exposes a preset selector — the underlying
/// `ah_automation_pacing::mouse::MouseMotion` builder lets adapter
/// authors who need finer control bypass the SDK and call the pacing
/// crate directly.  Surfaced as an SDK type so future fields
/// (overshoot probability, dwell time) can land without churning every
/// adapter's call sites.
#[derive(Debug, Clone, Copy, Default)]
pub struct MouseMotionOpts {
    /// Optional preset; `None` resolves to the default at the
    /// primitive's discretion.  When `Some`, the primitive consults the
    /// `ah_automation_pacing::mouse::Preset` mapping.
    pub preset: Option<ah_automation_pacing::mouse::Preset>,
}

impl MouseMotionOpts {
    /// Shortcut for `MouseMotionOpts { preset: Some(p) }`.
    pub fn from_preset(p: ah_automation_pacing::mouse::Preset) -> Self {
        Self { preset: Some(p) }
    }
}

/// Stub binding to an `ah browser` session.
///
/// Returns [`PrimitiveError::NotAvailable`] from every method until the
/// Electron + Playwright host materializes (AH-Browser M1–M3).  Adapter
/// authors building against the SDK today get a stable surface; the
/// stub disposition keeps the workspace building cleanly and the
/// integration tests deterministic.
///
/// # Wiring-up checklist (for when the runtime arrives)
///
/// 1. Replace [`Self::session_handle`] with a typed handle to the
///    subprocess (likely an `Arc<BrowserSessionRpc>` exported from
///    `ah-browser-rpc`, an as-yet-unmaterialized crate).
/// 2. Replace each `Err(NotAvailable(...))` body with the appropriate
///    `ah-browser-rpc` call.
/// 3. The SDK's public surface and the [`Primitive`] trait do not
///    change.
#[derive(Debug)]
pub struct BrowserPrimitive {
    /// Opaque handle stand-in for the live session.  Today's value is
    /// the bound `agent_browser_profile_id` (or any caller-supplied
    /// identifier) so the stub can be exercised in tests without a
    /// live runtime.
    session_handle: String,
}

impl BrowserPrimitive {
    /// Construct a stub primitive bound to `session_handle`.  The
    /// handle is currently informational; it is logged into the
    /// `NotAvailable` error so adapter authors can correlate failures
    /// back to the install that triggered them.
    pub fn new(session_handle: String) -> Self {
        Self { session_handle }
    }

    fn not_available(&self, op: &str) -> PrimitiveError {
        PrimitiveError::NotAvailable(format!(
            "ah browser runtime not yet wired (AH-Browser M1–M3): \
             {op} on session_handle={handle:?}",
            op = op,
            handle = self.session_handle,
        ))
    }
}

#[async_trait]
impl Primitive for BrowserPrimitive {
    async fn navigate(&self, _url: &str) -> Result<(), PrimitiveError> {
        Err(self.not_available("navigate"))
    }

    async fn type_with_cadence(
        &self,
        _locator: &str,
        _text: &str,
        _opts: &TypingCadenceOpts,
    ) -> Result<(), PrimitiveError> {
        Err(self.not_available("type_with_cadence"))
    }

    async fn click_with_motion(
        &self,
        _locator: &str,
        _opts: &MouseMotionOpts,
    ) -> Result<(), PrimitiveError> {
        Err(self.not_available("click_with_motion"))
    }

    async fn evaluate_json(&self, _script: &str) -> Result<serde_json::Value, PrimitiveError> {
        Err(self.not_available("evaluate_json"))
    }

    async fn screenshot(&self) -> Result<Vec<u8>, PrimitiveError> {
        Err(self.not_available("screenshot"))
    }
}

/// Stub binding to an `ah desktop` session.
///
/// Returns [`PrimitiveError::NotAvailable`] from every method until the
/// desktop runtime gains its RPC surface (tracked as part of the
/// Computer-Use work).  Same stub-disposition rationale as
/// [`BrowserPrimitive`].
#[derive(Debug)]
pub struct DesktopPrimitive {
    /// Opaque handle stand-in for the live session (the bound
    /// `desktop_session_id` today).
    session_handle: String,
}

impl DesktopPrimitive {
    /// Construct a stub primitive bound to `session_handle`.
    pub fn new(session_handle: String) -> Self {
        Self { session_handle }
    }

    fn not_available(&self, op: &str) -> PrimitiveError {
        PrimitiveError::NotAvailable(format!(
            "ah desktop runtime not yet wired (Computer-Use desktop RPC): \
             {op} on session_handle={handle:?}",
            op = op,
            handle = self.session_handle,
        ))
    }
}

#[async_trait]
impl Primitive for DesktopPrimitive {
    async fn navigate(&self, _url: &str) -> Result<(), PrimitiveError> {
        Err(self.not_available("navigate"))
    }

    async fn type_with_cadence(
        &self,
        _locator: &str,
        _text: &str,
        _opts: &TypingCadenceOpts,
    ) -> Result<(), PrimitiveError> {
        Err(self.not_available("type_with_cadence"))
    }

    async fn click_with_motion(
        &self,
        _locator: &str,
        _opts: &MouseMotionOpts,
    ) -> Result<(), PrimitiveError> {
        Err(self.not_available("click_with_motion"))
    }

    async fn evaluate_json(&self, _script: &str) -> Result<serde_json::Value, PrimitiveError> {
        Err(self.not_available("evaluate_json"))
    }

    async fn screenshot(&self) -> Result<Vec<u8>, PrimitiveError> {
        Err(self.not_available("screenshot"))
    }
}

// ---------------------------------------------------------------------------
// UiAdapter + Builder
// ---------------------------------------------------------------------------

/// One AMPA UI-automation adapter, parameterized by its primitive
/// implementation.
///
/// Construct via [`UiAdapterBuilder`].  The struct's fields are
/// public so adapter authors can introspect them directly; the
/// `request_human_attention` method enforces the manifest's
/// `may_request_human_attention` flag at the SDK boundary.
#[derive(Debug)]
pub struct UiAdapter<P: Primitive> {
    /// `ChatOrgInstallId` stringified — see [`AmpaAttentionOpts::install_id`].
    pub install_id: String,
    /// Channel type / adapter identifier — see [`AmpaAttentionOpts::adapter`].
    pub adapter: String,
    /// The parsed manifest that drives capability gating.
    pub manifest: AdapterManifest,
    /// The primitive the adapter drives.
    pub primitive: P,
}

/// Errors the [`UiAdapterBuilder`] can return.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The builder was finalized without an install id / adapter
    /// label set.  Adapters MUST identify themselves before the SDK
    /// will publish anything to the host (the install id is a load-
    /// bearing key on the `NotificationSource::AmpaAdapter` source).
    #[error("install identity not configured: call with_install before build_*")]
    MissingInstall,
    /// The builder was finalized without a manifest set.  The SDK
    /// cannot enforce capability gates without a manifest.
    #[error("manifest not configured: call with_manifest before build_*")]
    MissingManifest,
    /// The manifest's `adapter_class` is not [`AdapterClass::UiAutomation`].
    /// Only UI-automation manifests may construct a [`UiAdapter`].
    #[error(
        "manifest declares adapter_class={class:?}; the SDK only builds adapters for \
         adapter_class = ui_automation"
    )]
    NotUiAutomation {
        /// The class the manifest actually declared.
        class: AdapterClass,
    },
    /// The build target requires `requires_browser_profile = true`
    /// (for [`UiAdapterBuilder::build_browser`]) but the manifest did
    /// not declare it.
    #[error("build_browser requires requires_browser_profile = true in the manifest")]
    MissingBrowserBinding,
    /// The build target requires `requires_desktop_session = true`
    /// (for [`UiAdapterBuilder::build_desktop`]) but the manifest did
    /// not declare it.
    #[error("build_desktop requires requires_desktop_session = true in the manifest")]
    MissingDesktopBinding,
}

/// Builder for [`UiAdapter`].
///
/// The two-step `with_install` + `with_manifest` pattern lets adapter
/// authors decouple identity (which install they were spawned for)
/// from capability (which manifest the host loaded) — both are
/// passed to the SDK at session start.
#[derive(Debug, Default)]
pub struct UiAdapterBuilder {
    install_id: Option<String>,
    adapter: Option<String>,
    manifest: Option<AdapterManifest>,
}

impl UiAdapterBuilder {
    /// Construct an empty builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the adapter's parsed manifest.  Required before any
    /// `build_*` call.
    pub fn with_manifest(mut self, manifest: AdapterManifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    /// Set the install identity — `install_id` is the
    /// `ChatOrgInstallId` stringified; `adapter` is the channel-type
    /// label.  Both surface through
    /// [`NotificationSource::AmpaAdapter`](ah_notification_routing::NotificationSource::AmpaAdapter)
    /// when the adapter publishes a notification.
    pub fn with_install(mut self, install_id: String, adapter: String) -> Self {
        self.install_id = Some(install_id);
        self.adapter = Some(adapter);
        self
    }

    /// Finalize the builder for an `ah browser` binding.  Validates the
    /// manifest declares `adapter_class = ui_automation` and
    /// `requires_browser_profile = true`.
    pub fn build_browser(self) -> Result<UiAdapter<BrowserPrimitive>, BuildError> {
        let (install_id, adapter, manifest) = self.finish_identity()?;
        validate_ui_automation(&manifest)?;
        if !manifest.capabilities.requires_browser_profile {
            return Err(BuildError::MissingBrowserBinding);
        }
        // The stub holds the install id as the session handle so the
        // NotAvailable error path can attribute back to the originating
        // install.  When the runtime materializes, the handle is
        // replaced with the live `agent_browser_profile_id`.
        let primitive = BrowserPrimitive::new(install_id.clone());
        Ok(UiAdapter {
            install_id,
            adapter,
            manifest,
            primitive,
        })
    }

    /// Finalize the builder for an `ah desktop` binding.  Validates the
    /// manifest declares `adapter_class = ui_automation` and
    /// `requires_desktop_session = true`.
    pub fn build_desktop(self) -> Result<UiAdapter<DesktopPrimitive>, BuildError> {
        let (install_id, adapter, manifest) = self.finish_identity()?;
        validate_ui_automation(&manifest)?;
        if !manifest.capabilities.requires_desktop_session {
            return Err(BuildError::MissingDesktopBinding);
        }
        let primitive = DesktopPrimitive::new(install_id.clone());
        Ok(UiAdapter {
            install_id,
            adapter,
            manifest,
            primitive,
        })
    }

    fn finish_identity(self) -> Result<(String, String, AdapterManifest), BuildError> {
        let manifest = self.manifest.ok_or(BuildError::MissingManifest)?;
        let install_id = self.install_id.ok_or(BuildError::MissingInstall)?;
        let adapter = self.adapter.ok_or(BuildError::MissingInstall)?;
        Ok((install_id, adapter, manifest))
    }
}

fn validate_ui_automation(manifest: &AdapterManifest) -> Result<(), BuildError> {
    if manifest.capabilities.adapter_class != AdapterClass::UiAutomation {
        return Err(BuildError::NotUiAutomation {
            class: manifest.capabilities.adapter_class,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SDK-level error type
// ---------------------------------------------------------------------------

/// Errors surfaced by [`UiAdapter`] operations.
#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    /// The adapter's manifest set
    /// `capabilities.may_request_human_attention = false`, so the SDK
    /// refused to publish the notification.  See the crate-level
    /// "Manifest enforcement" docs for the rationale.
    #[error(
        "manifest forbids human-attention publication \
         (may_request_human_attention = false): the SDK refused to publish"
    )]
    ManifestForbidsHumanAttention,
    /// The underlying primitive returned an error.
    #[error(transparent)]
    Primitive(#[from] PrimitiveError),
    /// The underlying router returned an error.
    #[error(transparent)]
    Routing(#[from] RouterError),
    /// The manifest failed an SDK-side validation that the builder did
    /// not catch (e.g. a runtime-time check the spec adds in a later
    /// minor revision).  Preserved as a string so the error variant is
    /// stable across schema bumps.
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
}

impl<P: Primitive> UiAdapter<P> {
    /// Emit a human-attention request via the AMPA bridge.
    ///
    /// Enforces the manifest's `may_request_human_attention` flag: when
    /// the flag is `false`, returns
    /// [`SdkError::ManifestForbidsHumanAttention`] **before** invoking
    /// the router.  When the flag is `true`, delegates to
    /// [`ampa_request_human_attention`] (E.3 bridge) with the install
    /// identity from this adapter.
    ///
    /// The caller supplies the [`AmpaAttentionOpts`] but the SDK
    /// overwrites the `install_id` / `adapter` fields with this
    /// adapter's identity so the notification source is always
    /// attributable.  Callers that pass `String::new()` or arbitrary
    /// strings for those fields are silently corrected.
    pub async fn request_human_attention<R: NotificationRouter>(
        &self,
        router: &R,
        recipient: NotificationRecipient,
        org_id: String,
        opts: AmpaAttentionOpts,
    ) -> Result<Option<ResponsePayload>, SdkError> {
        if !self.manifest.capabilities.may_request_human_attention {
            tracing::warn!(
                install_id = %self.install_id,
                adapter = %self.adapter,
                "SDK refused human-attention publication: manifest's \
                 may_request_human_attention is false"
            );
            return Err(SdkError::ManifestForbidsHumanAttention);
        }

        // Force the source identity to this adapter — callers that
        // build the opts struct from a template often forget to set
        // these explicitly; rewriting at the SDK boundary keeps every
        // notification attributable.
        let opts = AmpaAttentionOpts {
            install_id: self.install_id.clone(),
            adapter: self.adapter.clone(),
            ..opts
        };

        let response = ampa_request_human_attention(router, recipient, org_id, opts).await?;
        Ok(response)
    }

    /// Wait for a natural send window using the manifest's
    /// [`ExpectedVolume`] hint as the density default.  Adapter
    /// authors that want to override density pass it explicitly.
    ///
    /// Returns the timestamp the SDK awaited until.
    pub async fn wait_for_natural_send_window<R: Rng + Send + ?Sized>(
        &self,
        active_window: ActiveWindow,
        density: Density,
        rng: &mut R,
    ) -> chrono::DateTime<chrono::Utc> {
        let scheduler = SendWindowScheduler::new(active_window, density, 0);
        ah_automation_pacing::pacing::wait_for_natural_send_window(&scheduler, rng).await
    }

    /// Convenience shortcut: pick a density from the manifest's
    /// [`ExpectedVolume`] and call [`Self::wait_for_natural_send_window`].
    ///
    /// Mapping: `LowMarketing` → [`Density::Low`], `ModerateSupport`
    /// → [`Density::Normal`], `HighThroughput` → [`Density::High`].
    pub async fn wait_for_natural_send_window_default<R: Rng + Send + ?Sized>(
        &self,
        active_window: ActiveWindow,
        rng: &mut R,
    ) -> chrono::DateTime<chrono::Utc> {
        let density = density_for_expected_volume(self.manifest.capabilities.expected_volume);
        self.wait_for_natural_send_window(active_window, density, rng).await
    }
}

// ---------------------------------------------------------------------------
// Manifest enforcement helpers (free functions — keeps the SDK
// composable with manifests parsed by other code paths).
// ---------------------------------------------------------------------------

/// Returns `true` when the manifest opts in to human-attention
/// publication.  Mirrors [`UiAdapter::request_human_attention`]'s
/// gate; useful for callers that want to short-circuit before
/// constructing the opts struct.
pub fn allows_human_attention(manifest: &AdapterManifest) -> bool {
    manifest.capabilities.may_request_human_attention
}

/// Returns the manifest's `required_executor_features` (Phase E.2's
/// placement-matcher input).  Surfaced as a free helper so adapter
/// authors can introspect their own placement requirements without
/// indexing into `manifest.capabilities` themselves.
pub fn required_executor_features(manifest: &AdapterManifest) -> &[RequiredFeature] {
    &manifest.capabilities.required_executor_features
}

/// Project the manifest's [`ExpectedVolume`] onto a typing preset.
///
/// Mapping (per the SDK spec § "Surface"):
///   * [`ExpectedVolume::LowMarketing`]    → [`TypingPreset::Thoughtful`]
///   * [`ExpectedVolume::ModerateSupport`] → [`TypingPreset::Quick`]
///   * [`ExpectedVolume::HighThroughput`]  → [`TypingPreset::Quick`]
///     **with reduced jitter** (the SDK applies the override at this
///     boundary so callers do not have to plumb the jitter shave
///     themselves).
pub fn default_typing_cadence_for_manifest(manifest: &AdapterManifest) -> TypingCadenceOpts {
    match manifest.capabilities.expected_volume {
        ExpectedVolume::LowMarketing => TypingCadenceOpts::preset(TypingPreset::Thoughtful),
        ExpectedVolume::ModerateSupport => TypingCadenceOpts::preset(TypingPreset::Quick),
        ExpectedVolume::HighThroughput => {
            // Quick preset with reduced jitter — the SDK favours a
            // tighter rhythm for high-throughput adapters so the per-
            // message wall-clock cost stays predictable.  Half the
            // jitter of the base preset.
            let mut cadence = TypingCadenceOpts::preset(TypingPreset::Quick);
            cadence.jitter *= 0.5;
            cadence
        }
    }
}

/// Project the manifest's [`ExpectedVolume`] onto a [`Density`] hint
/// for the idle-pacing scheduler.  Used by
/// [`UiAdapter::wait_for_natural_send_window_default`] but exposed
/// here so adapter authors can pick a density manually.
pub fn density_for_expected_volume(volume: ExpectedVolume) -> Density {
    match volume {
        ExpectedVolume::LowMarketing => Density::Low,
        ExpectedVolume::ModerateSupport => Density::Normal,
        ExpectedVolume::HighThroughput => Density::High,
    }
}

// ---------------------------------------------------------------------------
// Correlation_id helpers
// ---------------------------------------------------------------------------

/// A ULID-shaped correlation identifier.
///
/// AMPA's `tool/event` + `attention_response` replies carry a
/// `correlation_id` that the adapter SDK uses to route the response
/// back to the awaiting caller.  The id is generated by
/// [`Self::new_v7`] (UUIDv7 — lexicographic time-ordered) and rendered
/// as its canonical hyphenated string form on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct CorrelationId(pub String);

impl CorrelationId {
    /// Allocate a fresh ULID-shaped correlation id.
    pub fn new_v7() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    /// Borrow the underlying id as a string slice (for logging).
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CorrelationId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Errors [`PendingCorrelations`] can produce.
#[derive(Debug, thiserror::Error)]
pub enum CorrelationError {
    /// The correlation id was not registered (or was already resolved /
    /// dropped).  AMPA's protocol error response for an unknown
    /// correlation id collapses onto this variant.
    #[error("unknown correlation_id: {0}")]
    Unknown(String),
    /// The receiver side dropped before resolution arrived — the
    /// awaiting caller cancelled.  Returned by [`Self::Unknown`]'s
    /// sibling path in case the entry exists but the receiver is gone;
    /// kept distinct so adapter authors can choose to ignore late
    /// responses without spamming logs about unknown ids.
    #[error("receiver dropped for correlation_id: {0}")]
    ReceiverDropped(String),
}

/// In-flight map of awaited responses, keyed by [`CorrelationId`].
///
/// This is the adapter-side cousin of
/// [`ah_notification_routing::PendingAwaitRegistry`]: when the AMPA
/// protocol delivers `tool/event` or `attention_response` back, the
/// adapter routes it through [`Self::resolve`] to wake the awaiting
/// caller.  Adapter authors:
///
/// 1. Call [`Self::register`] to get a fresh `(id, receiver)` pair.
/// 2. Send `id` to the host as the `correlation_id` of the outbound
///    request.
/// 3. Await `receiver`.
/// 4. The adapter's inbound-handler loop calls [`Self::resolve`] when
///    a matching `correlation_id` arrives.
#[derive(Debug, Default)]
pub struct PendingCorrelations {
    pending: Arc<Mutex<std::collections::HashMap<String, oneshot::Sender<ResponsePayload>>>>,
}

impl PendingCorrelations {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a fresh correlation id and return the matching
    /// receiver.  The id is `tokio::sync::oneshot`-backed so the
    /// receiver resolves exactly once.
    pub async fn register(&self) -> (CorrelationId, oneshot::Receiver<ResponsePayload>) {
        let id = CorrelationId::new_v7();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.0.clone(), tx);
        (id, rx)
    }

    /// Resolve the correlation id with `response`, waking the awaiting
    /// caller.  Returns `Err(CorrelationError::Unknown)` if the id was
    /// never registered (or was already resolved), and
    /// `Err(CorrelationError::ReceiverDropped)` if the entry existed
    /// but the receiver was already dropped (caller cancelled).
    pub async fn resolve(
        &self,
        id: &CorrelationId,
        response: ResponsePayload,
    ) -> Result<(), CorrelationError> {
        let mut pending = self.pending.lock().await;
        let tx = pending.remove(&id.0).ok_or_else(|| CorrelationError::Unknown(id.0.clone()))?;
        tx.send(response).map_err(|_| CorrelationError::ReceiverDropped(id.0.clone()))?;
        Ok(())
    }

    /// Number of pending correlations.  Used by tests; exposed because
    /// adapter authors implementing graceful shutdown can wait for the
    /// count to reach zero before closing the AMPA stream.
    pub async fn len(&self) -> usize {
        self.pending.lock().await.len()
    }

    /// True when no correlations are pending.
    pub async fn is_empty(&self) -> bool {
        self.pending.lock().await.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_notification_routing::{
        AttentionKind, ContentFormat, NewNotification, Notification, NotificationKind,
        NotificationRecipient, NotificationSource, NotificationState, ResolvedNotification,
        Urgency,
    };

    /// Test-only mock router that records every publish + (optionally)
    /// resolves publish_and_await with a canned response.  Mirrors the
    /// pattern used by request_attention's tests.
    #[derive(Clone, Default)]
    struct MockRouter {
        recorded: Arc<Mutex<Vec<NewNotification>>>,
        canned_response: Option<ResponsePayload>,
    }

    impl MockRouter {
        fn new(canned: Option<ResponsePayload>) -> Self {
            Self {
                recorded: Arc::new(Mutex::new(Vec::new())),
                canned_response: canned,
            }
        }

        async fn recorded(&self) -> Vec<NewNotification> {
            self.recorded.lock().await.clone()
        }

        fn into_notification(body: &NewNotification) -> Notification {
            Notification {
                id: uuid::Uuid::now_v7(),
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
    impl NotificationRouter for MockRouter {
        async fn publish(&self, body: NewNotification) -> Result<Notification, RouterError> {
            let snap = body.clone();
            self.recorded.lock().await.push(body);
            Ok(Self::into_notification(&snap))
        }

        async fn publish_and_await(
            &self,
            body: NewNotification,
        ) -> Result<ResolvedNotification, RouterError> {
            let snap = body.clone();
            self.recorded.lock().await.push(body);
            match &self.canned_response {
                Some(payload) => {
                    tokio::task::yield_now().await;
                    Ok(ResolvedNotification {
                        notification: Self::into_notification(&snap),
                        response: payload.clone(),
                        responded_via_sink: "test-sink".to_string(),
                        responded_at: chrono::Utc::now(),
                    })
                }
                None => {
                    let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
                    let _ = rx.await;
                    Err(RouterError::Cancelled("mock never resolves".to_string()))
                }
            }
        }
    }

    fn ui_automation_manifest(allow_attention: bool) -> AdapterManifest {
        use ah_ampa_manifest::*;
        AdapterManifest {
            schema_version: SchemaVersion::V1_1,
            name: "ah-adapter-test-ui".to_string(),
            channel_type: "test_ui".to_string(),
            version: "1.0.0".to_string(),
            protocol_versions: vec![serde_json::Number::from(1)],
            binary: "/usr/local/lib/ah-adapters/test-ui".to_string(),
            args: vec![],
            transport: Transport::StdioJsonRpc {
                framing: "newline_delimited".to_string(),
            },
            capabilities: AdapterCapabilities {
                channel_type: None,
                conversation_unit: ConversationUnit::SlidingWindow,
                body_format: BodyFormat::Markdown,
                mention_resolution: MentionResolution::Addressed,
                auth_model: AuthModel::Credentials,
                webhook_signature_scheme: WebhookSignatureScheme::None,
                recommended_inbound_transport: InboundTransport::GatewayWs,
                attention_capability: AttentionCapability::FullReadActOnMention,
                supports_threading: ThreadingSupport::FlatReplies,
                supports_attachments: false,
                supports_voice: false,
                delivery_id_header: None,
                adapter_class: AdapterClass::UiAutomation,
                required_executor_features: vec![],
                requires_browser_profile: true,
                requires_desktop_session: false,
                requires_human_bootstrap: true,
                may_request_human_attention: allow_attention,
                session_persistence: SessionPersistence::CookiesInProfile,
                expected_volume: ExpectedVolume::LowMarketing,
                terms_of_service_url: Some("https://example.test/tos".to_string()),
                extras: serde_json::Map::new(),
            },
            install_form_schema: InstallFormSchema { fields: vec![] },
            custom_tools: vec![],
            common_tools_opt_in: vec![],
            security: SecurityProfile {
                sandbox: "vm_required".to_string(),
                filesystem_access: "configured_paths".to_string(),
                network_access: "outbound_only".to_string(),
                syscalls: vec![],
            },
            process_lifecycle: ProcessLifecycle {
                per_install_session: true,
                max_concurrent_sessions: 1,
                respawn_policy: RespawnPolicy::OnCrash,
            },
            minimum_host_version: "0.2.0".to_string(),
            extras: serde_json::Map::new(),
        }
    }

    fn sample_ampa_opts() -> AmpaAttentionOpts {
        AmpaAttentionOpts {
            install_id: "ignored".to_string(),
            adapter: "ignored".to_string(),
            kind: AttentionKind::LoginExpired,
            title: "Re-login required".to_string(),
            body: Some("session expired".to_string()),
            body_format: ContentFormat::Markdown,
            urgency: Urgency::High,
            expect_response: false,
            response_schema: None,
            expires_in_secs: None,
            visual_handoff_url: None,
        }
    }

    #[tokio::test]
    async fn sdk_request_human_attention_enforces_manifest_flag() {
        let manifest = ui_automation_manifest(false);
        let adapter = UiAdapterBuilder::new()
            .with_install("install-42".to_string(), "test_ui".to_string())
            .with_manifest(manifest)
            .build_browser()
            .expect("build");
        let router = MockRouter::new(Some(ResponsePayload::Acknowledge));

        let err = adapter
            .request_human_attention(
                &router,
                NotificationRecipient::User("op-1".to_string()),
                "tenant-A".to_string(),
                sample_ampa_opts(),
            )
            .await
            .expect_err("manifest forbids");
        assert!(matches!(err, SdkError::ManifestForbidsHumanAttention));
        // Router must not be consulted when the gate fails.
        assert!(router.recorded().await.is_empty(), "router not consulted");
    }

    #[tokio::test]
    async fn sdk_request_human_attention_publishes_when_manifest_allows() {
        let manifest = ui_automation_manifest(true);
        let adapter = UiAdapterBuilder::new()
            .with_install("install-7".to_string(), "test_ui".to_string())
            .with_manifest(manifest)
            .build_browser()
            .expect("build");
        let router = MockRouter::new(Some(ResponsePayload::Acknowledge));
        let out = adapter
            .request_human_attention(
                &router,
                NotificationRecipient::User("op-1".to_string()),
                "tenant-A".to_string(),
                sample_ampa_opts(),
            )
            .await
            .expect("publishes");
        // expect_response = false on the sample opts → Ok(None).
        assert!(out.is_none());
        let recorded = router.recorded().await;
        assert_eq!(recorded.len(), 1);
        let body = &recorded[0];
        // SDK forced the install identity onto the published source.
        match &body.source {
            NotificationSource::AmpaAdapter {
                install_id,
                adapter,
            } => {
                assert_eq!(install_id, "install-7");
                assert_eq!(adapter, "test_ui");
            }
            other => panic!("expected AmpaAdapter source, got {other:?}"),
        }
        // LoginExpired collapses to AmpaAttention at the AMPA bridge.
        assert_eq!(body.kind, NotificationKind::AmpaAttention);
    }

    #[tokio::test]
    async fn sdk_request_human_attention_with_expect_response_returns_payload() {
        let manifest = ui_automation_manifest(true);
        let adapter = UiAdapterBuilder::new()
            .with_install("install-9".to_string(), "test_ui".to_string())
            .with_manifest(manifest)
            .build_browser()
            .expect("build");
        let router = MockRouter::new(Some(ResponsePayload::Text {
            value: "654321".to_string(),
        }));
        let mut opts = sample_ampa_opts();
        opts.expect_response = true;
        let out = adapter
            .request_human_attention(
                &router,
                NotificationRecipient::User("op-1".to_string()),
                "tenant-A".to_string(),
                opts,
            )
            .await
            .expect("publishes");
        assert_eq!(
            out,
            Some(ResponsePayload::Text {
                value: "654321".to_string()
            })
        );
    }

    #[tokio::test]
    async fn sdk_correlation_id_round_trip() {
        let pending = PendingCorrelations::new();
        let (id, rx) = pending.register().await;
        assert!(!id.as_str().is_empty());
        assert_eq!(pending.len().await, 1);

        let payload = ResponsePayload::Text {
            value: "hello".to_string(),
        };
        pending.resolve(&id, payload.clone()).await.expect("resolve");
        let received = rx.await.expect("recv");
        assert_eq!(received, payload);
        assert!(pending.is_empty().await);
    }

    #[tokio::test]
    async fn sdk_correlation_id_resolve_unknown_returns_error() {
        let pending = PendingCorrelations::new();
        let fake = CorrelationId("does-not-exist".to_string());
        let err = pending.resolve(&fake, ResponsePayload::Acknowledge).await.expect_err("unknown");
        assert!(matches!(err, CorrelationError::Unknown(id) if id == "does-not-exist"));
    }

    #[tokio::test]
    async fn sdk_correlation_id_resolve_after_receiver_drop_returns_error() {
        let pending = PendingCorrelations::new();
        let (id, rx) = pending.register().await;
        drop(rx);
        let err = pending
            .resolve(&id, ResponsePayload::Acknowledge)
            .await
            .expect_err("receiver dropped");
        assert!(matches!(err, CorrelationError::ReceiverDropped(_)));
    }

    #[tokio::test]
    async fn sdk_browser_primitive_returns_not_available() {
        let prim = BrowserPrimitive::new("install-1".to_string());
        let err = prim.navigate("https://example.test/").await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(msg) if msg.contains("ah browser")));
        let err = prim
            .type_with_cadence(
                "input#x",
                "hi",
                &TypingCadenceOpts::preset(TypingPreset::Quick),
            )
            .await
            .expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim
            .click_with_motion("button.x", &MouseMotionOpts::default())
            .await
            .expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim.evaluate_json("1+1").await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim.screenshot().await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
    }

    #[tokio::test]
    async fn sdk_desktop_primitive_returns_not_available() {
        let prim = DesktopPrimitive::new("session-1".to_string());
        let err = prim.navigate("messages://").await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(msg) if msg.contains("ah desktop")));
        let err = prim
            .type_with_cadence(
                "AXTextField",
                "hi",
                &TypingCadenceOpts::preset(TypingPreset::Quick),
            )
            .await
            .expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim
            .click_with_motion("AXButton", &MouseMotionOpts::default())
            .await
            .expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim.evaluate_json("query").await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
        let err = prim.screenshot().await.expect_err("stub");
        assert!(matches!(err, PrimitiveError::NotAvailable(_)));
    }

    #[test]
    fn sdk_manifest_helpers_allows_human_attention() {
        let yes = ui_automation_manifest(true);
        let no = ui_automation_manifest(false);
        assert!(allows_human_attention(&yes));
        assert!(!allows_human_attention(&no));
    }

    #[test]
    fn sdk_manifest_helpers_required_executor_features_empty_by_default() {
        let m = ui_automation_manifest(true);
        assert!(required_executor_features(&m).is_empty());
    }

    #[test]
    fn sdk_manifest_helpers_default_typing_cadence_per_expected_volume() {
        let mut m = ui_automation_manifest(true);
        m.capabilities.expected_volume = ExpectedVolume::LowMarketing;
        let cadence = default_typing_cadence_for_manifest(&m);
        // LowMarketing → Thoughtful preset (~55 wpm).
        let thoughtful = TypingCadenceOpts::preset(TypingPreset::Thoughtful);
        assert!((cadence.target_wpm - thoughtful.target_wpm).abs() < f64::EPSILON);

        m.capabilities.expected_volume = ExpectedVolume::ModerateSupport;
        let cadence = default_typing_cadence_for_manifest(&m);
        let quick = TypingCadenceOpts::preset(TypingPreset::Quick);
        assert!((cadence.target_wpm - quick.target_wpm).abs() < f64::EPSILON);
        // ModerateSupport keeps the base Quick jitter.
        assert!((cadence.jitter - quick.jitter).abs() < f64::EPSILON);

        m.capabilities.expected_volume = ExpectedVolume::HighThroughput;
        let cadence = default_typing_cadence_for_manifest(&m);
        // HighThroughput keeps the Quick wpm but halves the jitter.
        assert!((cadence.target_wpm - quick.target_wpm).abs() < f64::EPSILON);
        assert!((cadence.jitter - quick.jitter * 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn sdk_manifest_helpers_density_per_expected_volume() {
        assert_eq!(
            density_for_expected_volume(ExpectedVolume::LowMarketing),
            Density::Low
        );
        assert_eq!(
            density_for_expected_volume(ExpectedVolume::ModerateSupport),
            Density::Normal
        );
        assert_eq!(
            density_for_expected_volume(ExpectedVolume::HighThroughput),
            Density::High
        );
    }

    #[test]
    fn builder_rejects_non_ui_automation_manifest() {
        let mut m = ui_automation_manifest(true);
        m.capabilities.adapter_class = AdapterClass::ApiNative;
        let err = UiAdapterBuilder::new()
            .with_install("install-1".to_string(), "test_ui".to_string())
            .with_manifest(m)
            .build_browser()
            .expect_err("rejects api_native");
        assert!(matches!(
            err,
            BuildError::NotUiAutomation {
                class: AdapterClass::ApiNative
            }
        ));
    }

    #[test]
    fn builder_rejects_browser_build_without_browser_profile() {
        let mut m = ui_automation_manifest(true);
        m.capabilities.requires_browser_profile = false;
        m.capabilities.requires_desktop_session = true;
        let err = UiAdapterBuilder::new()
            .with_install("install-1".to_string(), "test_ui".to_string())
            .with_manifest(m)
            .build_browser()
            .expect_err("rejects without browser binding");
        assert!(matches!(err, BuildError::MissingBrowserBinding));
    }

    #[test]
    fn builder_rejects_desktop_build_without_desktop_session() {
        let mut m = ui_automation_manifest(true);
        m.capabilities.requires_desktop_session = false;
        m.capabilities.requires_browser_profile = true;
        let err = UiAdapterBuilder::new()
            .with_install("install-1".to_string(), "test_ui".to_string())
            .with_manifest(m)
            .build_desktop()
            .expect_err("rejects without desktop binding");
        assert!(matches!(err, BuildError::MissingDesktopBinding));
    }

    #[test]
    fn builder_requires_install_and_manifest() {
        let err = UiAdapterBuilder::new()
            .with_manifest(ui_automation_manifest(true))
            .build_browser()
            .expect_err("missing install");
        assert!(matches!(err, BuildError::MissingInstall));

        let err = UiAdapterBuilder::new()
            .with_install("install-1".to_string(), "test_ui".to_string())
            .build_browser()
            .expect_err("missing manifest");
        assert!(matches!(err, BuildError::MissingManifest));
    }

    #[test]
    fn builder_succeeds_for_valid_desktop_manifest() {
        let mut m = ui_automation_manifest(true);
        m.capabilities.requires_browser_profile = false;
        m.capabilities.requires_desktop_session = true;
        let adapter = UiAdapterBuilder::new()
            .with_install("install-1".to_string(), "imessage".to_string())
            .with_manifest(m)
            .build_desktop()
            .expect("build_desktop");
        assert_eq!(adapter.install_id, "install-1");
        assert_eq!(adapter.adapter, "imessage");
    }

    #[test]
    fn correlation_id_is_uuid_v7_shaped() {
        let id = CorrelationId::new_v7();
        // UUID v7 stringifies to 36 chars (8-4-4-4-12 with hyphens).
        assert_eq!(id.as_str().len(), 36);
        // v7 nibble at position 14 is '7'.
        assert_eq!(id.as_str().chars().nth(14), Some('7'));
    }
}
