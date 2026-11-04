// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enrollment authority the platform's orchestrator mints a managed
//! host's token through (`specs/Executor-Enrollment.md` §3.1.1, "The phased
//! plan", K2, decisions D4 and D6).
//!
//! "Managed" is a platform claim, not an executor's: the platform mints a
//! managed-class claim into the enrollment token of every managed host it
//! provisions, and the issuance records it (`issued_svids.executor_class`).
//! This type is the only producer of such a claim. It is not reachable from any
//! REST route: the operator bootstrap-token mint, self-enrollment and
//! `/vm-sessions/launch` all mint standard tokens, and the redemption takes
//! the class from the token alone. The platform's
//! `executor_orchestrator::Orchestrator` holds it
//! (`Orchestrator::with_managed_enrollment`) and mints once per provisioned
//! host, after the host's lease intent and before its substrate create.

use std::sync::Arc;

use ah_local_db::{ManagedExecutorClass, ManagedHostOs};
use ah_platform_api::executor_orchestrator::{
    HostBinding, ManagedHostEnrollment, ManagedHostEnrollmentRequest, ManagedHostEnrollmentToken,
};
use async_trait::async_trait;

use super::tokens::{BootstrapTokenIssuer, BootstrapTokenScope};

/// Mints managed-class enrollment tokens with a [`BootstrapTokenIssuer`]
/// (the issuer whose tokens `POST /api/v1/executors/enroll` redeems).
#[derive(Clone)]
pub struct ManagedHostTokenMinter {
    issuer: Arc<BootstrapTokenIssuer>,
}

impl ManagedHostTokenMinter {
    /// A minter over `issuer`, normally the enrollment service's
    /// (`EnrollmentService::token_issuer`).
    pub fn new(issuer: Arc<BootstrapTokenIssuer>) -> Self {
        Self { issuer }
    }

    /// The bootstrap scope of `request`'s host: executor-scoped, org-level,
    /// with the managed class the platform provisioned it as. A host bound to
    /// a single principal is owned by that principal (`owner_user_id`), which
    /// is the binding the managed placement rule reads.
    pub fn scope_for(
        request: &ManagedHostEnrollmentRequest,
    ) -> Result<BootstrapTokenScope, String> {
        let os = ManagedHostOs::parse(&request.os).ok_or_else(|| {
            format!(
                "a managed host's operating system must be linux, windows or macos, not {:?}",
                request.os
            )
        })?;
        let (owner_user_id, single_principal) = match &request.binding {
            HostBinding::MultiPrincipal => (None, false),
            HostBinding::SinglePrincipal { user_id } if !user_id.trim().is_empty() => {
                (Some(user_id.clone()), true)
            }
            HostBinding::SinglePrincipal { .. } => {
                return Err("a single-principal managed host must name its principal".to_string());
            }
        };
        Ok(BootstrapTokenScope {
            vm_id: request.executor_id.clone(),
            org_id: request.org_id.clone(),
            team_id: None,
            owner_user_id,
            project_id: None,
            session: None,
            managed: Some(ManagedExecutorClass {
                os,
                single_principal,
            }),
            feature_set_hint: Vec::new(),
            expires_at: None,
        })
    }
}

#[async_trait]
impl ManagedHostEnrollment for ManagedHostTokenMinter {
    async fn mint(
        &self,
        request: &ManagedHostEnrollmentRequest,
    ) -> Result<ManagedHostEnrollmentToken, String> {
        let minted =
            self.issuer.mint(Self::scope_for(request)?).map_err(|error| error.to_string())?;
        Ok(ManagedHostEnrollmentToken {
            token: minted.token,
            jti: minted.jti,
            expires_at_unix: minted.exp_unix,
        })
    }
}
