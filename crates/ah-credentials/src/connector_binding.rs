// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a SaaS connector egress broker's **binding table** holds, and the load
//! that fills one from the vault (`specs/Department-SaaS-Connectors.md`
//! § "Credential Vault Acquisition and Egress Brokering", item 2 "The
//! bindings", and § "The out-of-uid broker for connector hosts (M8)", items 1
//! and 3).
//!
//! A binding table is the set of credentials one broker relay serves, each
//! behind its placeholder `ah_broker_ref:<service>:<credential>`. There are two
//! kinds of table, and each binds one kind of credential:
//!
//! * a **session's** table binds the connectors' `[[credentials]]`: what the
//!   session's own requests may use (the launcher broker of decision F);
//! * an **approved call's** table binds the called connector's
//!   `[[executor_credentials]]`: the write-scoped credential that only an
//!   approved call's execution may use, never the session
//!   (`specs/Department-SaaS-Connectors.md` § "The executor's write
//!   credential").
//!
//! [`ConnectorBindingSpec::kind`] says which kind a spec binds, and
//! [`load_binding_table`] refuses a spec its table does not accept before it
//! reads anything out of the vault. So an executor credential cannot reach a
//! session's broker by a caller passing the wrong list: that is exactly the
//! write credential reaching the session.
//!
//! The specs are non-secret (a name, a service, a host list), so they can be
//! computed by one process and bound by another, which is what M8's
//! out-of-uid broker service needs (the launcher's frozen binding list kept by
//! the REST server, handed to the service per approved call). The specs are
//! computed from connector manifests by `ah_extensions::connector_binding`;
//! this module owns the type because the load that consumes it reads the
//! vault, and the Extensions crate sits above this one.
//!
//! The load ([`load_connector_relay`], [`load_approved_call_relay`]) is Unix
//! only, like the broker: it is the one place a connector secret is read back
//! out of the vault and used.

/// Which manifest declaration a binding comes from, and so which binding table
/// may serve it.
///
/// Serialized as `session_credential` / `executor_credential`: the wire form
/// of the frozen binding list a session's record keeps on the REST server
/// (platform TPWI connector hosts rule 5; DSC M8 item 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorBindingKind {
    /// A connector's `[[credentials]]` entry: the session's own credential,
    /// served by the session's broker.
    SessionCredential,
    /// A connector's `[[executor_credentials]]` entry: the write-scoped
    /// credential served only by an approved call's broker.
    ExecutorCredential,
}

impl ConnectorBindingKind {
    /// The manifest table the credential is declared in, for messages.
    pub const fn manifest_table(self) -> &'static str {
        match self {
            Self::SessionCredential => "[[credentials]]",
            Self::ExecutorCredential => "[[executor_credentials]]",
        }
    }
}

/// Which broker a binding table is loaded for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingTable {
    /// A session's broker: binds only [`ConnectorBindingKind::SessionCredential`].
    Session,
    /// One approved call's broker: binds only
    /// [`ConnectorBindingKind::ExecutorCredential`]. (Item 1 of the M8
    /// subsection adds a held read's `[[credentials]]` once the executor runs
    /// held reads; no executor does yet, so the table refuses them.)
    ApprovedCall,
}

impl BindingTable {
    /// Whether this table may serve a binding of `kind`.
    pub const fn accepts(self, kind: ConnectorBindingKind) -> bool {
        matches!(
            (self, kind),
            (Self::Session, ConnectorBindingKind::SessionCredential)
                | (Self::ApprovedCall, ConnectorBindingKind::ExecutorCredential)
        )
    }

    /// The table, for messages.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Session => "a session's binding table",
            Self::ApprovedCall => "an approved call's binding table",
        }
    }
}

/// One credential a broker should serve.
///
/// Not secret: it names a credential, never holds one. Its serde form (field
/// names as here, unknown fields refused) is the wire form of a session's
/// frozen binding list, which the REST server keeps in its session connector
/// record and copies into each approved call's plan (platform TPWI connector
/// hosts rules 5 and 9; DSC M8 items 3 and 6).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorBindingSpec {
    /// The connector Extension that declares the credential, named in
    /// every refusal to bind it (`stripe-finance`).
    pub connector: String,
    /// The vault service the credential is sealed under and its
    /// placeholder names (`quickbooks`): the connector manifest's declared
    /// `service` (operator decision H).
    pub service: String,
    /// The credential name (`qbo-oauth`).
    pub credential: String,
    /// The hosts the connector manifest declares
    /// (`[connector_policy] allowed_egress_hosts`). The broker releases the
    /// credential only to the hosts in **both** this list and the list
    /// sealed with the credential, so neither a manifest nor a stale
    /// credential can widen where it goes. `None` for an OAuth bundle uses
    /// the sealed list alone; a static credential then must carry its own.
    pub manifest_hosts: Option<Vec<String>>,
    /// Which declaration the credential comes from, and so which binding
    /// table may serve it ([`BindingTable::accepts`]).
    pub kind: ConnectorBindingKind,
}

#[cfg(unix)]
pub use vault_load::{
    VaultTokenService, load_approved_call_relay, load_binding_table, load_connector_relay,
};

/// The hand-off from the sealed credentials to `ah-credential-broker`.
#[cfg(unix)]
mod vault_load {
    use std::cell::RefCell;

    use ah_credential_broker::destination::ConnectorEgressPolicy;
    use ah_credential_broker::relay::{
        ClientAuthStyle, ConnectorRelay, OAuthTokenService, OAuthTokenSet, PersistError,
        PersistRequest, RefreshRequest, RefreshedTokens, TokenRefreshError,
    };
    use ah_domain_types::egress_host::{SealedCredentialShape, credential_release_hosts};
    use ah_vault::{ServiceCredentialKind, Vault};
    use anyhow::{Context as _, Result, anyhow, bail};
    use serde_json::{Value, json};
    use zeroize::Zeroizing;

    use super::{BindingTable, ConnectorBindingSpec};
    use crate::service_oauth::{
        ClientAuth, OAuthBundle, TokenRequestFailure, profile_for, refresh_access_token, url_host,
    };

    /// Run a future to completion on a fresh single-threaded runtime on its own
    /// thread, so the sync broker trait can be called from inside or outside
    /// a tokio runtime.
    fn block_on<F>(future: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("build the refresh runtime")
                        .block_on(future)
                })
                .join()
                .expect("the refresh thread does not panic")
        })
    }

    /// The broker's [`OAuthTokenService`]: refreshes over HTTP and seals the new
    /// token set back into the vault.
    pub struct VaultTokenService {
        vault: RefCell<Vault>,
    }

    impl OAuthTokenService for VaultTokenService {
        fn refresh(
            &self,
            request: &RefreshRequest<'_>,
        ) -> Result<RefreshedTokens, TokenRefreshError> {
            let auth = match request.client_auth {
                ClientAuthStyle::Body => ClientAuth::Body,
                ClientAuthStyle::Basic => ClientAuth::Basic,
            };
            let answer = block_on(refresh_access_token(
                request.token_url,
                request.client_id,
                request.client_secret,
                auth,
                request.refresh_token,
            ))
            .map_err(|failure| match failure {
                TokenRequestFailure::Rejected => TokenRefreshError::Rejected,
                TokenRequestFailure::Malformed => TokenRefreshError::Malformed,
                _ => TokenRefreshError::Transport,
            })?;
            Ok(RefreshedTokens {
                access_token: Zeroizing::new(answer.access_token.clone()),
                refresh_token: answer.refresh_token.clone().map(Zeroizing::new),
                expires_in_secs: answer.expires_in,
            })
        }

        fn persist(&self, request: &PersistRequest<'_>) -> Result<(), PersistError> {
            let (service, credential) =
                (request.reference.service(), request.reference.credential());
            let mut vault = self.vault.borrow_mut();
            let current =
                vault.open_service_credential(credential, service).map_err(|_| PersistError)?;
            let mut payload: Value = serde_json::from_slice(&current).map_err(|_| PersistError)?;
            payload["secret"] = json!(request.access_token);
            let oauth =
                payload.get_mut("oauth").and_then(Value::as_object_mut).ok_or(PersistError)?;
            if let Some(refresh) = request.refresh_token {
                oauth.insert("refresh_token".to_string(), json!(refresh));
            }
            oauth.insert("expires_at".to_string(), json!(request.expires_at));
            let bytes = Zeroizing::new(serde_json::to_vec(&payload).map_err(|_| PersistError)?);
            vault
                .seal_service_credential(credential, service, &bytes)
                .map(|_| ())
                .map_err(|_| PersistError)
        }
    }

    /// [`load_binding_table`] for a session's broker: binds only
    /// `[[credentials]]` specs.
    pub fn load_connector_relay(
        vault: Vault,
        specs: &[ConnectorBindingSpec],
    ) -> Result<(ConnectorRelay, VaultTokenService)> {
        load_binding_table(vault, specs, BindingTable::Session)
    }

    /// [`load_binding_table`] for one approved call's broker: binds only
    /// `[[executor_credentials]]` specs.
    pub fn load_approved_call_relay(
        vault: Vault,
        specs: &[ConnectorBindingSpec],
    ) -> Result<(ConnectorRelay, VaultTokenService)> {
        load_binding_table(vault, specs, BindingTable::ApprovedCall)
    }

    /// Load `specs` out of an **unlocked** vault into the relay of a `table`
    /// broker, and the token service that refreshes and re-seals them.
    ///
    /// The whole load is refused, before anything is read out of the vault,
    /// if any spec is of a kind `table` does not accept. Every host list is
    /// re-validated by the broker; a credential whose sealed list and manifest
    /// list share no host is refused here, not at first use.
    pub fn load_binding_table(
        mut vault: Vault,
        specs: &[ConnectorBindingSpec],
        table: BindingTable,
    ) -> Result<(ConnectorRelay, VaultTokenService)> {
        if let Some(spec) = specs.iter().find(|spec| !table.accepts(spec.kind)) {
            return Err(anyhow!(
                "it is declared in {} and {} does not bind that kind",
                spec.kind.manifest_table(),
                table.describe()
            ))
            .with_context(|| cannot_bind(spec));
        }
        let mut relay = ConnectorRelay::new();
        for spec in specs {
            bind_one(&mut vault, &mut relay, spec).with_context(|| cannot_bind(spec))?;
        }
        Ok((
            relay,
            VaultTokenService {
                vault: RefCell::new(vault),
            },
        ))
    }

    /// The context every refusal to bind `spec` carries.
    fn cannot_bind(spec: &ConnectorBindingSpec) -> String {
        format!(
            "connector '{}' credential '{}' (vault service '{}') cannot be bound to the egress \
             broker",
            spec.connector, spec.credential, spec.service
        )
    }

    /// Load one `spec` into `relay` ([`load_binding_table`]).
    fn bind_one(
        vault: &mut Vault,
        relay: &mut ConnectorRelay,
        spec: &ConnectorBindingSpec,
    ) -> Result<()> {
        let sealed_ids = vault
            .service_credential_ids()
            .map_err(|e| anyhow!("list the vault's service credentials: {e}"))?;
        if !sealed_ids.contains(&ah_vault::svc_object_id(&spec.credential, &spec.service)) {
            bail!(
                "it is not sealed in the vault; run `ah credentials add --service {} \
                 --credential {}`",
                spec.service,
                spec.credential
            );
        }
        let sealed = vault
            .open_service_credential(&spec.credential, &spec.service)
            .map_err(|e| anyhow!("open {}:{}: {e}", spec.service, spec.credential))?;
        let payload: Value = serde_json::from_slice(&sealed).map_err(|_| {
            anyhow!(
                "{}:{} is not a service credential payload",
                spec.service,
                spec.credential
            )
        })?;
        // An `aws-provisioner` secret is read only by the process that mints
        // AWS sessions (AWC-AREQ2, Credential Threat Model control 15): the
        // broker never lends it, whatever a manifest declares.
        if payload
            .get("kind")
            .and_then(Value::as_str)
            .and_then(ServiceCredentialKind::parse)
            .is_some_and(|kind| !kind.is_injectable())
        {
            bail!(
                "{}:{} is an aws-provisioner credential: its secret only mints AWS sessions and \
                 is never lent to a connector",
                spec.service,
                spec.credential
            );
        }
        if payload.get("oauth").is_some() {
            let bundle = OAuthBundle::from_payload(&payload)?;
            let profile = profile_for(&spec.service)
                .ok_or_else(|| anyhow!("{} is not an OAuth connector service", spec.service))?;
            let token_hosts: Vec<String> = url_host(profile.token_url).into_iter().collect();
            // The one release rule the REST credential status reports too.
            let hosts = credential_release_hosts(
                SealedCredentialShape::OAuthBundle,
                &bundle.allowed_egress_hosts,
                spec.manifest_hosts.as_deref(),
            );
            let policy = ConnectorEgressPolicy::new(&spec.service, &hosts, &token_hosts)
                .map_err(|e| anyhow!("{e}"))?;
            let auth = match ClientAuth::parse(&bundle.client_auth) {
                Some(ClientAuth::Basic) => ClientAuthStyle::Basic,
                _ => ClientAuthStyle::Body,
            };
            let tokens = OAuthTokenSet::new(
                bundle.access_token.clone(),
                bundle.refresh_token.clone(),
                bundle.expires_at,
                bundle.client_id.clone(),
                bundle.client_secret.clone(),
                bundle.token_url.clone(),
                auth,
            );
            relay
                .register_oauth(&spec.credential, policy, tokens)
                .map_err(|e| anyhow!("{e}"))?;
        } else {
            let secret =
                payload.get("secret").and_then(Value::as_str).unwrap_or_default().to_string();
            let sealed_hosts: Vec<String> = payload
                .get("allowed_egress_hosts")
                .and_then(Value::as_array)
                .map(|hosts| hosts.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if spec.manifest_hosts.is_none() && sealed_hosts.is_empty() {
                bail!(
                    "{}:{} carries no allowed egress hosts and no manifest list was given; \
                     refusing to bind a credential that could go anywhere",
                    spec.service,
                    spec.credential
                );
            }
            let hosts = credential_release_hosts(
                SealedCredentialShape::Static,
                &sealed_hosts,
                spec.manifest_hosts.as_deref(),
            );
            let policy = ConnectorEgressPolicy::new(&spec.service, &hosts, &[])
                .map_err(|e| anyhow!("{e}"))?;
            relay
                .register_static(&spec.credential, policy, secret)
                .map_err(|e| anyhow!("{e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each table serves exactly one kind: a session's never an executor
    /// credential (the write credential reaching the session), an approved
    /// call's never a session credential.
    #[test]
    fn each_binding_table_accepts_exactly_its_own_kind() {
        use ConnectorBindingKind::{ExecutorCredential, SessionCredential};
        assert!(BindingTable::Session.accepts(SessionCredential));
        assert!(!BindingTable::Session.accepts(ExecutorCredential));
        assert!(BindingTable::ApprovedCall.accepts(ExecutorCredential));
        assert!(!BindingTable::ApprovedCall.accepts(SessionCredential));
    }

    /// The wire form of a frozen binding list entry: the field names, the
    /// kind's spelling, and a refusal of any field it does not know (a record
    /// that does not read back must not read as a narrower one).
    #[test]
    fn a_binding_spec_has_a_stable_wire_form() {
        let spec = ConnectorBindingSpec {
            connector: "quickbooks-accounting".to_string(),
            service: "quickbooks".to_string(),
            credential: "qbo-oauth".to_string(),
            manifest_hosts: Some(vec!["quickbooks.api.intuit.com".to_string()]),
            kind: ConnectorBindingKind::ExecutorCredential,
        };
        let wire = serde_json::to_value(&spec).expect("serializes");
        assert_eq!(
            wire,
            serde_json::json!({
                "connector": "quickbooks-accounting",
                "service": "quickbooks",
                "credential": "qbo-oauth",
                "manifest_hosts": ["quickbooks.api.intuit.com"],
                "kind": "executor_credential",
            })
        );
        assert_eq!(
            serde_json::from_value::<ConnectorBindingSpec>(wire).expect("reads back"),
            spec
        );
        assert_eq!(
            serde_json::to_value(ConnectorBindingKind::SessionCredential).expect("kind"),
            serde_json::json!("session_credential")
        );
        let mut extra = serde_json::to_value(&spec).expect("serializes");
        extra["scope"] = serde_json::json!("all");
        assert!(serde_json::from_value::<ConnectorBindingSpec>(extra).is_err());
    }
}
