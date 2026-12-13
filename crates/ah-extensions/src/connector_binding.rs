// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **binding specs** a SaaS connector's credentials need: computed from
//! connector manifests and approved-call plans, and loaded into a broker relay
//! by `ah_credentials::connector_binding`
//! (`specs/Department-SaaS-Connectors.md` § "Credential Vault Acquisition and
//! Egress Brokering", item 2 "The bindings", and § "The out-of-uid broker for
//! connector hosts (M8)", items 1 and 3).
//!
//! A spec is keyed on the vault service the manifest entry declares (operator
//! decision H): the service is the `<svc>` of the placeholder the connector
//! is given, `ah_broker_ref:<service>:<name>`, so the binding a broker looks
//! up for a placeholder is the vault entry sealed under that service; the
//! Extension's own name keys nothing. Each spec carries its
//! [`ConnectorBindingKind`]: a session's `[[credentials]]`
//! ([`connector_binding_specs`]) or a connector's `[[executor_credentials]]`
//! ([`executor_binding_specs`], [`approved_call_binding_specs`]), which only an
//! approved call's table binds ([`BindingTable::accepts`]).
//!
//! Nothing here reads a secret: the specs are what a launcher can hand to
//! another process that holds the vault.

pub use ah_credentials::connector_binding::{
    BindingTable, ConnectorBindingKind, ConnectorBindingSpec,
};
use anyhow::{Result, anyhow, bail};

use crate::approved_call::ApprovedCallPlan;
use crate::schema::{Credential, ExtensionManifest};

/// The bindings a session's broker serves: one per `[[credentials]]` entry of
/// every `saas-connector` among `extensions` (an Extension with
/// `[connector_policy]`), of kind [`ConnectorBindingKind::SessionCredential`],
/// with the connector manifest's `allowed_egress_hosts` as the list the sealed
/// hosts are intersected with.
///
/// Extensions without `[connector_policy]` are skipped: their credentials
/// are not brokered. A connector credential without a declared service
/// (which manifest validation refuses) and one `(service, name)` declared
/// by two connectors (the relay binds a placeholder once, and neither
/// manifest's host list may widen or narrow the other's) are refused.
///
/// A connector's `[[executor_credentials]]` are never among them: those are
/// [`executor_binding_specs`].
pub fn connector_binding_specs<'a>(
    extensions: impl IntoIterator<Item = &'a ExtensionManifest>,
) -> Result<Vec<ConnectorBindingSpec>> {
    binding_specs(
        extensions,
        ConnectorBindingKind::SessionCredential,
        |manifest| &manifest.credentials,
    )
}

/// The executor bindings of the connectors among `extensions`: one per
/// `[[executor_credentials]]` entry of every `saas-connector`, of kind
/// [`ConnectorBindingKind::ExecutorCredential`], under the same rules as
/// [`connector_binding_specs`]. Only an approved call's binding table binds
/// them.
pub fn executor_binding_specs<'a>(
    extensions: impl IntoIterator<Item = &'a ExtensionManifest>,
) -> Result<Vec<ConnectorBindingSpec>> {
    binding_specs(
        extensions,
        ConnectorBindingKind::ExecutorCredential,
        |manifest| &manifest.executor_credentials,
    )
}

/// The bindings of one approved call: the plan's executor credentials
/// ([`ApprovedCallPlan::credentials`], already `[[executor_credentials]]`
/// only), each released to the connector's `allowed_egress_hosts`.
pub fn approved_call_binding_specs(plan: &ApprovedCallPlan) -> Vec<ConnectorBindingSpec> {
    plan.credentials
        .iter()
        .map(|binding| ConnectorBindingSpec {
            connector: plan.connector.clone(),
            service: binding.service.clone(),
            credential: binding.credential.clone(),
            manifest_hosts: Some(plan.allowed_egress_hosts.clone()),
            kind: ConnectorBindingKind::ExecutorCredential,
        })
        .collect()
}

/// The specs of `kind` for the credentials `declared` selects from each
/// connector among `extensions` ([`connector_binding_specs`]).
fn binding_specs<'a>(
    extensions: impl IntoIterator<Item = &'a ExtensionManifest>,
    kind: ConnectorBindingKind,
    declared: impl Fn(&ExtensionManifest) -> &[Credential],
) -> Result<Vec<ConnectorBindingSpec>> {
    let mut specs: Vec<ConnectorBindingSpec> = Vec::new();
    for manifest in extensions {
        let Some(policy) = &manifest.connector_policy else {
            continue;
        };
        for credential in declared(manifest) {
            let service = credential.service.clone().ok_or_else(|| {
                anyhow!(
                    "connector {} declares credential {} without the vault service it is \
                     sealed under",
                    manifest.name,
                    credential.name
                )
            })?;
            if specs
                .iter()
                .any(|spec| spec.service == service && spec.credential == credential.name)
            {
                bail!(
                    "{service}:{} is declared by more than one connector of this session; \
                     a placeholder is bound once",
                    credential.name
                );
            }
            specs.push(ConnectorBindingSpec {
                connector: manifest.name.clone(),
                service,
                credential: credential.name.clone(),
                manifest_hosts: Some(policy.allowed_egress_hosts.clone()),
                kind,
            });
        }
    }
    Ok(specs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approved_call::{ApprovedCallSandbox, plan_approved_call};

    fn manifest(text: &str) -> ExtensionManifest {
        let manifest: ExtensionManifest = toml::from_str(text).expect("parses");
        manifest.validate().expect("validates");
        manifest
    }

    /// A connector with a session read key and an executor write key.
    const LEDGER: &str = r#"
name = "ledger"
version = "1.0.0"
description = "test connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "ledger"
type = "stdio"
command = "ledger-server"

[[credentials]]
name = "ledger-read"
service = "ledger"
kind = "api_key"
inject_as = { env = "LEDGER_API_KEY" }

[[executor_credentials]]
name = "ledger-write"
service = "ledger"
kind = "api_key"
scopes = ["refunds:write"]
inject_as = { env = "LEDGER_API_KEY" }

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.ledger.test"]
read_only_tools = [{ tool = "ledger.balance.get", capability = "ledger.read" }]
write_gated_tools = [
  { tool = "ledger.refunds.create", capability = "ledger.categorize", artifact_dir = "out/refunds" },
]
"#;

    /// An Extension without `[connector_policy]`: its credential is not
    /// brokered.
    const PLAIN: &str = r#"
name = "plain"
version = "1.0.0"
description = "not a connector"

[[credentials]]
name = "plain-key"
service = "plain"
kind = "api_key"
inject_as = { env = "PLAIN_KEY" }
"#;

    fn spec(credential: &str, kind: ConnectorBindingKind) -> ConnectorBindingSpec {
        ConnectorBindingSpec {
            connector: "ledger".into(),
            service: "ledger".into(),
            credential: credential.into(),
            manifest_hosts: Some(vec!["api.ledger.test".into()]),
            kind,
        }
    }

    /// The session's specs are its `[[credentials]]` as before, now marked
    /// session credentials, and never the executor's write key; the executor
    /// specs are the `[[executor_credentials]]`, marked executor credentials,
    /// and only an approved call's table accepts them.
    #[test]
    fn executor_credentials_bind_with_the_executor_kind_and_session_specs_are_unchanged() {
        let ledger = manifest(LEDGER);
        let plain = manifest(PLAIN);

        let session = connector_binding_specs([&ledger, &plain]).expect("session specs");
        assert_eq!(
            session,
            [spec("ledger-read", ConnectorBindingKind::SessionCredential)]
        );

        let executor = executor_binding_specs([&ledger, &plain]).expect("executor specs");
        assert_eq!(
            executor,
            [spec(
                "ledger-write",
                ConnectorBindingKind::ExecutorCredential
            )]
        );

        for spec in &session {
            assert!(BindingTable::Session.accepts(spec.kind));
            assert!(!BindingTable::ApprovedCall.accepts(spec.kind));
        }
        for spec in &executor {
            assert!(BindingTable::ApprovedCall.accepts(spec.kind));
            assert!(!BindingTable::Session.accepts(spec.kind));
        }
    }

    /// An approved call's plan binds the connector's executor credentials as
    /// executor specs, released to the connector's declared hosts: the same
    /// specs the manifest gives.
    #[test]
    fn an_approved_calls_plan_binds_its_executor_credentials() {
        let ledger = manifest(LEDGER);
        let plan = plan_approved_call(
            "ledger",
            "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
            &ledger,
            false,
            ApprovedCallSandbox::default(),
            crate::approved_call::ApprovedCallSession::unregistered_on_trusted_server(),
        )
        .expect("planned");
        assert_eq!(
            approved_call_binding_specs(&plan),
            executor_binding_specs([&ledger]).expect("executor specs")
        );
    }

    /// One `(service, name)` declared by two connectors is refused in either
    /// kind: a placeholder is bound once.
    #[test]
    fn a_credential_declared_by_two_connectors_is_refused_in_either_kind() {
        let ledger = manifest(LEDGER);
        let twin = manifest(&LEDGER.replacen("name = \"ledger\"\n", "name = \"ledger-twin\"\n", 1));
        for result in [
            connector_binding_specs([&ledger, &twin]),
            executor_binding_specs([&ledger, &twin]),
        ] {
            let error = result.expect_err("declared twice").to_string();
            assert!(error.contains("a placeholder is bound once"), "{error}");
        }
    }
}
