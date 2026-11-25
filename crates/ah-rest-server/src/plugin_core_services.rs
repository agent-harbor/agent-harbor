// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core providers (protocol 1.4, `specs/Plugin-Framework.md` § Services and
//! Composition, "Core providers"; the operator's decision (2) of 2026-11-22,
//! milestones/2026-11-04-Promotion-Monitor.milestones.org PMON-M4): service
//! implementations the **server** provides to consumer plugins, so the server
//! makes the forge calls with its own credential and plugins never receive a
//! secret.
//!
//! The one core provider today is `core:github`, the server's
//! `forge.provider@1.1` for GitHub ([`crate::plugin_forge_github`]),
//! registered at startup when a GitHub token is configured for it. The
//! supervisor tells the host which core providers exist through the
//! [`CORE_PROVIDERS_ENV`] variable of the host's environment (a list of ids
//! and interfaces, never a credential); the host lists them to a consumer
//! beside its plugin providers and sends a call to one of them on its stdout
//! as a `service/invoke` line tagged with the consumer's tenant. This module
//! decides each such line:
//!
//!   - a call from a **shared-tier** execution is refused (`shared-tier`);
//!   - a call naming no core provider this server has is refused
//!     (`no-provider`);
//!   - a plugin that the tenant's `hello` did not name with a `consumes` entry
//!     for the interface at **minor 1 or later** (`"version": "1.1"`) is
//!     refused (`not-granted`): a consumer written against 1.0 (`^1`) knows
//!     no capability flag of 1.1 and is never offered a core provider, which
//!     serves only the 1.1 reads; a plugin the tenant has not enabled is
//!     absent from that `hello`, so it is refused too;
//!   - otherwise the call goes to the provider, and its answer (or its error
//!     with a code) is written back as one `service/result` line tagged with
//!     the same tenant.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use ah_plugin_protocol::forge_refs::{FORGE_PROVIDER_INTERFACE, FORGE_REFS_MINOR};
use ah_plugin_protocol::messages::HelloParams;
use ah_plugin_protocol::services::{
    CORE_PROVIDER_PREFIX, InterfaceVersion, SERVICE_ERROR_INVALID, SERVICE_ERROR_NO_PROVIDER,
    SERVICE_ERROR_NOT_GRANTED, SERVICE_ERROR_SHARED_TIER, SERVICE_RESULT_METHOD, ServiceInterface,
    ServiceInvokeParams, ServiceResultParams, VersionReq, negotiate, parse_consumes,
};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::plugin_forge_github::{
    BatchOptions, CORE_GITHUB_PROVIDER_ID, ForgeCallError, GITHUB_FORGE, GithubForgeProvider,
    GithubTokenSource, ReqwestTransport,
};
use crate::plugin_frames::DEFAULT_TENANT;

/// The host environment variable naming the core providers (JSON:
/// `[{ "id", "interface", "forge"? }]`). Absent: the core provides nothing.
pub const CORE_PROVIDERS_ENV: &str = "AH_PLUGIN_HOST_CORE_PROVIDERS";

/// How many core service calls the supervisor runs at once per host
/// generation; further calls wait (each waits on the provider's own queue).
pub const MAX_CONCURRENT_CORE_CALLS: usize = 256;

/// A service the core implements for consumer plugins.
#[async_trait::async_trait]
pub trait CoreServiceProvider: Send + Sync {
    /// The provider id (`core:github`); starts with [`CORE_PROVIDER_PREFIX`].
    fn id(&self) -> &str;
    /// The interface and the minor it implements (`forge.provider@1.1`).
    fn interface(&self) -> ServiceInterface;
    /// The forge it serves (`RepoRef.provider`), if it is a forge provider.
    fn forge(&self) -> Option<&str>;
    /// Answer one call.
    async fn invoke(&self, method: &str, args: &Value) -> Result<Value, ForgeCallError>;
}

#[async_trait::async_trait]
impl CoreServiceProvider for GithubForgeProvider {
    fn id(&self) -> &str {
        CORE_GITHUB_PROVIDER_ID
    }

    fn interface(&self) -> ServiceInterface {
        ServiceInterface {
            name: FORGE_PROVIDER_INTERFACE.to_string(),
            version: InterfaceVersion::new(1, FORGE_REFS_MINOR),
        }
    }

    fn forge(&self) -> Option<&str> {
        Some(GITHUB_FORGE)
    }

    async fn invoke(&self, method: &str, args: &Value) -> Result<Value, ForgeCallError> {
        GithubForgeProvider::invoke(self, method, args).await
    }
}

/// The registered core providers.
static PROVIDERS: RwLock<Vec<Arc<dyn CoreServiceProvider>>> = RwLock::new(Vec::new());

/// Register a core provider (a later one with the same id replaces it).
/// Called by the server at startup, before it spawns the plugin host, and by
/// tests.
pub fn register_core_provider(provider: Arc<dyn CoreServiceProvider>) {
    let mut all = PROVIDERS.write().unwrap_or_else(|p| p.into_inner());
    all.retain(|p| p.id() != provider.id());
    all.push(provider);
}

/// Remove every core provider (tests).
pub fn clear_core_providers() {
    PROVIDERS.write().unwrap_or_else(|p| p.into_inner()).clear();
}

/// The core provider with `id`, if registered.
pub fn core_provider(id: &str) -> Option<Arc<dyn CoreServiceProvider>> {
    PROVIDERS
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|p| p.id() == id)
        .cloned()
}

/// The [`CORE_PROVIDERS_ENV`] value for the host, or `None` when the core
/// provides nothing. It names ids and interfaces only.
pub fn host_env_value() -> Option<String> {
    let all = PROVIDERS.read().unwrap_or_else(|p| p.into_inner());
    if all.is_empty() {
        return None;
    }
    let list: Vec<Value> = all
        .iter()
        .map(|p| {
            let mut entry = json!({ "id": p.id(), "interface": p.interface().as_string() });
            if let Some(forge) = p.forge() {
                entry["forge"] = json!(forge);
            }
            entry
        })
        .collect();
    Some(Value::Array(list).to_string())
}

/// Register the core providers this server's configuration asks for: today
/// `core:github` when a GitHub token is configured ([`GithubTokenSource`]).
/// Only behind `experimental.plugins`; a configuration error is logged and
/// leaves the provider out (plugins then find no GitHub provider), it does not
/// stop the server.
pub fn register_configured_core_providers() {
    if !crate::plugin_frames::plugin_frames_enabled() {
        return;
    }
    let paths = config_core::paths::discover_paths(None);
    let loaded = config_core::load_all(&paths, None).ok();
    let source = GithubTokenSource::from_env_and_config(loaded.as_ref().map(|l| &l.json));
    match source.resolve() {
        Ok(Some((token, url))) => match ReqwestTransport::new(url.clone(), token) {
            Ok(transport) => {
                register_core_provider(Arc::new(GithubForgeProvider::start(
                    Arc::new(transport),
                    BatchOptions::default(),
                )));
                tracing::info!(endpoint = %url, "plugins: the core's GitHub forge provider is on");
            }
            Err(err) => warn!(error = %err, "plugins: the core's GitHub forge provider is off"),
        },
        Ok(None) => debug!("plugins: no GitHub token configured; no core GitHub provider"),
        Err(err) => warn!(error = %err, "plugins: the core's GitHub forge provider is off"),
    }
}

/// The plugins each tenant's `hello` declared as consumers, with their
/// `consumes` requirements. The supervisor's stdout pump keeps one per host
/// generation, so a reload starts from the new `hello`s.
#[derive(Debug, Default, Clone)]
pub struct CoreServiceGrants {
    consumes: HashMap<String, BTreeMap<String, Vec<(String, VersionReq)>>>,
}

impl CoreServiceGrants {
    /// Record a tenant's `hello` (a later one for the tenant replaces it).
    pub fn record_hello(&mut self, tenant: &str, hello: &HelloParams) {
        let plugins = hello
            .plugins
            .iter()
            .map(|manifest| {
                let reqs = parse_consumes(&Value::Object(manifest.extra.clone()))
                    .into_iter()
                    .map(|c| (c.interface, c.req))
                    .collect();
                (manifest.id.clone(), reqs)
            })
            .collect();
        self.consumes.insert(tenant.to_string(), plugins);
    }

    /// The interface version `plugin` (enabled for `tenant`) may call
    /// `provided` at, or `None`: it must consume the interface with a
    /// requirement of at least minor 1 (`"1.1"`) that `provided` satisfies.
    pub fn allows(
        &self,
        tenant: &str,
        plugin: &str,
        provided: &ServiceInterface,
    ) -> Option<InterfaceVersion> {
        self.consumes
            .get(tenant)?
            .get(plugin)?
            .iter()
            .filter(|(name, _)| *name == provided.name)
            .find_map(|(_, req)| match req {
                VersionReq::AtLeast { minor, .. } if *minor >= FORGE_REFS_MINOR => {
                    negotiate(req, provided.version)
                }
                _ => None,
            })
    }
}

/// What to do with one `service/invoke` line.
pub enum CoreServiceDecision {
    /// Call `provider` and answer `params`.
    Invoke {
        tenant: String,
        provider: Arc<dyn CoreServiceProvider>,
        params: ServiceInvokeParams,
    },
    /// Answer at once with this refusal.
    Refuse {
        tenant: Option<String>,
        result: ServiceResultParams,
    },
    /// Nothing can be answered: the line names no request id.
    Drop,
}

/// Decide a `service/invoke` line from its routing tag and params, against
/// the consumers the tenant's `hello` declared. Pure but for the provider
/// lookup; the call itself is [`answer`].
pub fn decide(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &CoreServiceGrants,
) -> CoreServiceDecision {
    let Some(request_id) =
        params.get("requestId").and_then(Value::as_str).filter(|s| !s.is_empty())
    else {
        warn!("plugin-host: a service/invoke without a requestId; dropped");
        return CoreServiceDecision::Drop;
    };
    let plugin = params.get("plugin").and_then(Value::as_str);
    let tenant_tag = tenant.map(str::to_string);
    let refuse = |code: &str, message: String| CoreServiceDecision::Refuse {
        tenant: tenant_tag.clone(),
        result: ServiceResultParams::refused(request_id, plugin, code, message),
    };
    if scope == Some("shared") {
        return refuse(
            SERVICE_ERROR_SHARED_TIER,
            "a core provider answers tenant-tier consumers only".to_string(),
        );
    }
    let params: ServiceInvokeParams = match serde_json::from_value(params.clone()) {
        Ok(p) => p,
        Err(err) => {
            return refuse(
                SERVICE_ERROR_INVALID,
                format!("a malformed service/invoke: {err}"),
            );
        }
    };
    let (Some(plugin), Some(provider_id)) = (params.plugin.clone(), params.provider.clone()) else {
        return refuse(
            SERVICE_ERROR_INVALID,
            "a service/invoke to the core must name its plugin and provider".to_string(),
        );
    };
    let Some(provider) = provider_id
        .starts_with(CORE_PROVIDER_PREFIX)
        .then(|| core_provider(&provider_id))
        .flatten()
    else {
        return refuse(
            SERVICE_ERROR_NO_PROVIDER,
            format!("this server has no core provider {provider_id}"),
        );
    };
    let provided = provider.interface();
    match ServiceInterface::parse(&params.interface) {
        Some(asked)
            if asked.name == provided.name && asked.version.major == provided.version.major => {}
        _ => {
            return refuse(
                SERVICE_ERROR_INVALID,
                format!(
                    "{provider_id} provides {}, not {}",
                    provided.as_string(),
                    params.interface
                ),
            );
        }
    }
    let tenant = tenant.unwrap_or(DEFAULT_TENANT).to_string();
    if grants.allows(&tenant, &plugin, &provided).is_none() {
        return refuse(
            SERVICE_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} does not consume {} at minor {}.{FORGE_REFS_MINOR} or later for \
                 tenant {tenant}, so the core's provider {provider_id} is not offered to it",
                provided.name, provided.version.major
            ),
        );
    }
    CoreServiceDecision::Invoke {
        tenant,
        provider,
        params,
    }
}

/// Call the provider for a decided call and build the `service/result`.
pub async fn answer(
    provider: &Arc<dyn CoreServiceProvider>,
    params: &ServiceInvokeParams,
) -> ServiceResultParams {
    let plugin = params.plugin.as_deref();
    match provider.invoke(&params.method, &params.args).await {
        Ok(value) => ServiceResultParams::answered(&params.request_id, plugin, value),
        Err(err) => {
            debug!(plugin, method = %params.method, code = err.code, "core provider call failed");
            ServiceResultParams::refused(&params.request_id, plugin, err.code, err.message)
        }
    }
}

/// The `service/result` line written to the host's stdin, tagged with the
/// tenant the call came from.
pub fn result_line(tenant: Option<&str>, result: &ServiceResultParams) -> String {
    json!({ "method": SERVICE_RESULT_METHOD, "tenant": tenant, "params": result }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(plugins: Value) -> HelloParams {
        serde_json::from_value(json!({ "protocol": "1.4", "plugins": plugins })).unwrap()
    }

    #[test]
    fn only_a_consumer_of_minor_1_1_or_later_is_offered_a_core_provider() {
        let mut g = CoreServiceGrants::default();
        g.record_hello(
            "org-a",
            &hello(json!([
                { "id": "monitor", "version": "1",
                  "consumes": [{ "interface": "forge.provider", "version": "1.1" }] },
                { "id": "repo-stats", "version": "1",
                  "consumes": [{ "interface": "forge.provider", "version": "^1" }] },
                { "id": "ci-only", "version": "1",
                  "consumes": [{ "interface": "ci.provider", "version": "1.1" }] },
                { "id": "one-oh", "version": "1",
                  "consumes": [{ "interface": "forge.provider", "version": "1.0" }] },
            ])),
        );
        let provided = ServiceInterface::parse("forge.provider@1.1").unwrap();
        assert_eq!(
            g.allows("org-a", "monitor", &provided),
            Some(InterfaceVersion::new(1, 1))
        );
        assert_eq!(
            g.allows("org-a", "repo-stats", &provided),
            None,
            "a ^1 consumer"
        );
        // A "1.0" requirement also predates the 1.1 flags (a review mutation
        // that dropped the minor-1 guard survived the ^1 case alone).
        assert_eq!(
            g.allows("org-a", "one-oh", &provided),
            None,
            "a 1.0 consumer"
        );
        assert_eq!(
            g.allows("org-a", "ci-only", &provided),
            None,
            "another interface"
        );
        assert_eq!(
            g.allows("org-b", "monitor", &provided),
            None,
            "another tenant"
        );
        // A consumer that needs a later minor than the core provides.
        g.record_hello(
            "org-a",
            &hello(json!([{ "id": "monitor", "version": "1",
                "consumes": [{ "interface": "forge.provider", "version": "1.2" }] }])),
        );
        assert_eq!(g.allows("org-a", "monitor", &provided), None);
    }

    #[test]
    fn calls_are_refused_with_their_code() {
        clear_core_providers();
        let mut g = CoreServiceGrants::default();
        g.record_hello(
            "org-a",
            &hello(json!([{ "id": "monitor", "version": "1",
                "consumes": [{ "interface": "forge.provider", "version": "1.1" }] }])),
        );
        let call = |provider: &str| {
            json!({ "requestId": "r1", "interface": "forge.provider@1.1", "method": "compareRefs",
                    "args": {}, "plugin": "monitor", "provider": provider })
        };
        let code = |d: CoreServiceDecision| match d {
            CoreServiceDecision::Refuse { result, .. } => result.code,
            CoreServiceDecision::Invoke { .. } => Some("invoke".into()),
            CoreServiceDecision::Drop => None,
        };
        assert_eq!(
            code(decide(
                Some("tenant"),
                Some("org-a"),
                &call("core:github"),
                &g
            ))
            .as_deref(),
            Some(SERVICE_ERROR_NO_PROVIDER),
            "no provider registered"
        );
        assert_eq!(
            code(decide(Some("shared"), None, &call("core:github"), &g)).as_deref(),
            Some(SERVICE_ERROR_SHARED_TIER)
        );
        assert_eq!(
            code(decide(
                Some("tenant"),
                Some("org-a"),
                &json!({ "plugin": "monitor" }),
                &g
            )),
            None,
            "no request id: dropped"
        );
        assert_eq!(
            code(decide(
                Some("tenant"),
                Some("org-a"),
                &json!({ "requestId": "r1", "interface": "forge.provider@1.1",
                         "method": "compareRefs", "args": {} }),
                &g
            ))
            .as_deref(),
            Some(SERVICE_ERROR_INVALID),
            "no plugin or provider"
        );
    }
}
