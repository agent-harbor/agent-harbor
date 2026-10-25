// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M11 (WS15)** — the outer-repo wiring that connects the
//! commercial share backends (built in the `ah-platform-api` submodule) to the
//! OSS metering / enforced-SSO seams in [`crate::share_metering`].
//!
//! # Why the adapters live HERE
//!
//! The dependency edge runs `ah-rest-server` → `ah-platform-api` (a
//! cross-workspace `path` dependency; see this crate's `Cargo.toml`). A platform
//! crate therefore CANNOT name the OSS seam traits without forming a cycle, so the
//! commercial backends are concrete types keyed off platform-local mirror structs
//! ([`ShareOpenRecord`] / [`ShareLoginRequest`]). `ah-rest-server` is the one crate
//! that can name BOTH the OSS traits ([`ConcurrentShareMeter`] / [`GranteeSsoGate`])
//! AND those concrete types, so the thin trait adapters — and the map from the OSS
//! [`ShareOpenEvent`] to the platform mirror inputs — belong here.
//!
//! # Compile-time vs. runtime gating
//!
//! `ah-platform-api` is an UNCONDITIONAL dependency of `ah-rest-server` (there is
//! no `platform` Cargo feature; the platform plane is selected at RUNTIME by
//! [`crate::server`]'s `is_real_hosted`, exactly like the DB-backed
//! `platform_router` merge). These `impl` blocks therefore compile in every build
//! — including the pure-OSS default build — but they change NOTHING there: they are
//! only reachable once [`install_share_backends`] runs, and that is called ONLY on
//! the real-hosted boot path (where a [`HostedCell`] is `Some`). Every non-hosted
//! deployment leaves [`crate::state::AppState::share_meter`] /
//! [`crate::state::AppState::grantee_sso_gate`] `None` — the inert OSS default.
//!
//! [`HostedCell`]: ah_platform_api::hosted_cell::HostedCell

use ah_platform_api::hosted_cell::ShareBackends;
use ah_platform_api::share_metering::{
    ShareMeter, ShareOpenRecord, ShareParticipantClass as PlatformShareParticipantClass,
};
use ah_platform_api::share_policy::ShareScope as PlatformShareScope;
use ah_platform_api::share_sso_gate::{ShareLoginRequest, ShareSsoGate};
use ah_rest_api_contract::sharing::ShareScope as OssShareScope;
use async_trait::async_trait;

use crate::share_metering::{
    ConcurrentShareMeter, GranteeSsoGate, ShareOpenEvent, ShareParticipantClass,
};
use crate::state::AppState;

/// Map the OSS participant class to the platform mirror enum.
fn platform_class(class: ShareParticipantClass) -> PlatformShareParticipantClass {
    match class {
        ShareParticipantClass::Viewer => PlatformShareParticipantClass::Viewer,
        ShareParticipantClass::Driver => PlatformShareParticipantClass::Driver,
    }
}

/// Map the OSS audience scope (the API-contract enum) to the platform mirror enum.
fn platform_scope(scope: OssShareScope) -> PlatformShareScope {
    match scope {
        OssShareScope::OrgMembers => PlatformShareScope::OrgMembers,
        OssShareScope::SignedIn => PlatformShareScope::SignedIn,
        OssShareScope::AnyoneWithLink => PlatformShareScope::AnyoneWithLink,
    }
}

/// Build the platform metering input ([`ShareOpenRecord`]) from an OSS open event.
fn open_record(event: &ShareOpenEvent) -> ShareOpenRecord {
    ShareOpenRecord {
        org_id: event.org_id.clone(),
        session_id: event.session_id.clone(),
        grant_id: event.grant_id.clone(),
        actor: event.actor.clone(),
        class: platform_class(event.class),
    }
}

/// Build the platform enforced-SSO input ([`ShareLoginRequest`]) from an OSS open
/// event (the gate consults only the tenant, grantee identity, and audience scope).
fn login_request(event: &ShareOpenEvent) -> ShareLoginRequest {
    ShareLoginRequest {
        org_id: event.org_id.clone(),
        actor: event.actor.clone(),
        scope: platform_scope(event.scope),
    }
}

/// Adapter: the commercial concurrency-metering backend fulfils the OSS metering
/// seam. `record_open` is fire-and-forget on the OSS side (returns `()`), so a
/// backend/store error is logged to the audit target and swallowed — a metering
/// hiccup must never fail the viewer/driver's open (the SSO/policy gate is what
/// blocks; the meter only reports).
#[async_trait]
impl ConcurrentShareMeter for ShareMeter {
    async fn record_open(&self, event: &ShareOpenEvent) {
        if let Err(err) = ShareMeter::record_open(self, &open_record(event)).await {
            tracing::warn!(
                target: "ah_audit",
                event = "share_open_metering_failed",
                org_id = %event.org_id,
                session_id = %event.session_id,
                class = event.class.as_str(),
                error = %err,
                "commercial share metering failed to record an external open (swallowed)"
            );
        }
    }
}

/// Adapter: the commercial enforced-SSO gate fulfils the OSS grantee-login seam.
/// The gate is fail-closed by construction; an `Err(reason)` is propagated to the
/// caller, which maps it to `403`.
#[async_trait]
impl GranteeSsoGate for ShareSsoGate {
    async fn check_grantee_login(&self, event: &ShareOpenEvent) -> Result<(), String> {
        ShareSsoGate::check_grantee_login(self, &login_request(event)).await
    }
}

/// Install the commercial share backends from a booted [`HostedCell`] into the
/// server's [`AppState`] seams. Called ONLY on the real-hosted boot path; the
/// OSS/non-hosted path never calls this and keeps both seams `None`.
///
/// The `Arc<ShareMeter>` / `Arc<ShareSsoGate>` coerce to the seam's
/// `Arc<dyn ConcurrentShareMeter>` / `Arc<dyn GranteeSsoGate>` via the `impl`s above.
///
/// [`HostedCell`]: ah_platform_api::hosted_cell::HostedCell
pub fn install_share_backends(state: &mut AppState, backends: &ShareBackends) {
    state.share_meter = Some(backends.meter.clone());
    state.grantee_sso_gate = Some(backends.sso_gate.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::sharing::ShareMode;

    fn event(scope: OssShareScope, class: ShareParticipantClass) -> ShareOpenEvent {
        ShareOpenEvent {
            org_id: "org-1".into(),
            session_id: "sess-1".into(),
            grant_id: "grant-1".into(),
            actor: Some("user-42".into()),
            scope,
            mode: ShareMode::View,
            class,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn participant_class_maps_1to1() {
        assert_eq!(
            platform_class(ShareParticipantClass::Viewer),
            PlatformShareParticipantClass::Viewer
        );
        assert_eq!(
            platform_class(ShareParticipantClass::Driver),
            PlatformShareParticipantClass::Driver
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn scope_maps_1to1() {
        assert_eq!(
            platform_scope(OssShareScope::OrgMembers),
            PlatformShareScope::OrgMembers
        );
        assert_eq!(
            platform_scope(OssShareScope::SignedIn),
            PlatformShareScope::SignedIn
        );
        assert_eq!(
            platform_scope(OssShareScope::AnyoneWithLink),
            PlatformShareScope::AnyoneWithLink
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn open_record_carries_the_metering_fields() {
        let ev = event(OssShareScope::SignedIn, ShareParticipantClass::Driver);
        let rec = open_record(&ev);
        assert_eq!(rec.org_id, "org-1");
        assert_eq!(rec.session_id, "sess-1");
        assert_eq!(rec.grant_id, "grant-1");
        assert_eq!(rec.actor.as_deref(), Some("user-42"));
        assert_eq!(rec.class, PlatformShareParticipantClass::Driver);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn login_request_carries_tenant_actor_scope() {
        let ev = event(OssShareScope::OrgMembers, ShareParticipantClass::Viewer);
        let req = login_request(&ev);
        assert_eq!(req.org_id, "org-1");
        assert_eq!(req.actor.as_deref(), Some("user-42"));
        assert_eq!(req.scope, PlatformShareScope::OrgMembers);
        // An anonymous open drops the actor (the gate treats it as un-authenticated).
        let anon = ShareOpenEvent { actor: None, ..ev };
        assert_eq!(login_request(&anon).actor, None);
    }
}
