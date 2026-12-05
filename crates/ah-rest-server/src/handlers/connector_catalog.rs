// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Department Connector catalog served by
//! `GET /api/v1/extensions?category=saas-connector` and
//! `?category=department-preset` (`specs/REST-Service/API.md` §"Extensions",
//! `specs/Department-SaaS-Connectors.md` §"WebUI Surface", milestone M6).
//!
//! The server lists the Extensions of the category from the same layered
//! store `--with` resolves through (`LayeredExtensionStore::list_by_category`:
//! installed Extensions first, a built-in shadowed by an installed one of its
//! name never appears) and projects each manifest onto the wire types of
//! `ah_rest_api_contract::connector_catalog`. Values are the manifest's own,
//! including the credentials a connector declares and the `ah credentials
//! add` command that seals each (the Configure Credentials wizard's source);
//! nothing is written, and the vault is not read: whether a connector's
//! credentials are sealed is not part of this listing.

use ah_extensions::builtin::{CategorizedExtension, ExtensionSource, InstalledWithBuiltins};
use ah_extensions::schema::{ConnectorPolicy, Credential, ExtensionManifest};
use ah_rest_api_contract::connector_catalog::{
    ConnectorAccessModeNode, ConnectorCatalogExtension, ConnectorCatalogResponse,
    ConnectorDeclaredCredentialNode, ConnectorPolicyNode, ConnectorWriteGatedToolNode,
};
use ah_rest_api_contract::org::ExtensionCatalogSource;

/// The command of the built-in connector server, whose `--mode` argument is
/// the access-policy mode (`specs/Department-SaaS-Connectors.md` §"The
/// connector server"). Another server's `--mode` means whatever that server
/// says it means, so it is not read as a connector access mode.
const CONNECTOR_SERVER_COMMAND: &str = "ah-mcp-connector";

/// The `--mode` value of `args`, written as `--mode <value>` or
/// `--mode=<value>` (the server's own grammar). `None` when there is none.
fn mode_argument(args: &[String]) -> Option<&str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--mode" {
            return iter.next().map(String::as_str);
        }
        if let Some(value) = arg.strip_prefix("--mode=") {
            return Some(value);
        }
    }
    None
}

/// The option key of an argument that is exactly `${options.<key>}`.
fn option_reference(argument: &str) -> Option<&str> {
    argument
        .strip_prefix("${options.")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|key| !key.is_empty())
}

/// The access-policy mode of the first `ah-mcp-connector` server of
/// `manifest` that takes a `--mode` argument: a literal argument is a fixed
/// mode; a `${options.<key>}` argument is selectable, defaulting to the
/// option's default, with the option's `enum` values as the choices.
pub fn access_mode(manifest: &ExtensionManifest) -> Option<ConnectorAccessModeNode> {
    let argument = manifest
        .mcp_servers
        .iter()
        .filter(|server| server.command.as_deref() == Some(CONNECTOR_SERVER_COMMAND))
        .find_map(|server| server.args.as_deref().and_then(mode_argument))?;
    match option_reference(argument) {
        None => Some(ConnectorAccessModeNode {
            default: Some(argument.to_string()),
            option: None,
            values: vec![argument.to_string()],
        }),
        Some(key) => {
            let option = manifest.option(key);
            Some(ConnectorAccessModeNode {
                default: option
                    .and_then(|option| option.default.as_ref())
                    .map(|value| value.as_interpolation_string()),
                option: Some(key.to_string()),
                values: option.map(|option| option.enum_values.clone()).unwrap_or_default(),
            })
        }
    }
}

fn policy_node(policy: &ConnectorPolicy) -> ConnectorPolicyNode {
    ConnectorPolicyNode {
        department: policy.department.clone(),
        allowed_egress_hosts: policy.allowed_egress_hosts.clone(),
        shield_patterns: policy.shield_patterns.clone(),
        read_only_tools: policy.read_only_tool_names().map(str::to_string).collect(),
        write_gated_tools: policy
            .write_gated_tools
            .iter()
            .map(|rule| ConnectorWriteGatedToolNode {
                tool: rule.tool.clone(),
                // The wire field keeps its name: the rule's capability's
                // bundle, the category the proposal routes to.
                approval_category: rule.approval_category().unwrap_or_default().to_string(),
                amount_field: rule.amount_field.clone(),
                artifact_dir: rule.artifact_dir.clone(),
            })
            .collect(),
        forbidden_tools: policy.forbidden_tools.clone(),
    }
}

/// The wire form of one declared credential: the manifest's facts and the
/// shared `ah credentials add` command ([`Credential::add_command`], the
/// text the `ah workspace init --with` hint prints too).
fn declared_credential_node(credential: &Credential) -> ConnectorDeclaredCredentialNode {
    ConnectorDeclaredCredentialNode {
        name: credential.name.clone(),
        service: credential.service.clone(),
        kind: credential.kind.as_str().to_string(),
        scopes: credential.scopes.clone(),
        add_command: credential.add_command(),
    }
}

/// The wire entry of a connector or preset Extension.
pub fn connector_extension(
    name: &str,
    manifest: &ExtensionManifest,
    source: &ExtensionSource,
) -> ConnectorCatalogExtension {
    ConnectorCatalogExtension {
        name: name.to_string(),
        title: manifest.title.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        categories: manifest.categories.clone(),
        source: match source {
            ExtensionSource::Installed(_) => ExtensionCatalogSource::Installed,
            ExtensionSource::Builtin(_) => ExtensionCatalogSource::BuiltIn,
        },
        depends_on: manifest.depends_on.clone(),
        connector_policy: manifest.connector_policy.as_ref().map(policy_node),
        access_mode: manifest.connector_policy.as_ref().and_then(|_| access_mode(manifest)),
        // Connectors only, as the policy: a preset's credentials are its
        // members', each listed on its own card.
        credentials: declared_credentials(manifest, &manifest.credentials),
        executor_credentials: declared_credentials(manifest, &manifest.executor_credentials),
    }
}

/// `credentials` as wire nodes when `manifest` is a connector (it has a
/// `[connector_policy]`), else none.
fn declared_credentials(
    manifest: &ExtensionManifest,
    credentials: &[Credential],
) -> Vec<ConnectorDeclaredCredentialNode> {
    if manifest.connector_policy.is_none() {
        return Vec::new();
    }
    credentials.iter().map(declared_credential_node).collect()
}

/// The catalog of every Extension of `category` reachable from `store`.
/// `category` is `saas-connector` or `department-preset`; the caller checks.
pub fn connector_catalog(
    store: &InstalledWithBuiltins,
    category: &str,
) -> ConnectorCatalogResponse {
    let listing = store.layered().list_by_category(category);
    let extensions = listing
        .entries
        .iter()
        .map(
            |CategorizedExtension {
                 name,
                 manifest,
                 source,
             }| connector_extension(name, manifest, source),
        )
        .collect();
    ConnectorCatalogResponse {
        extensions,
        problems: listing.problems,
    }
}

/// The layered Extension store the server serves connectors from: the
/// installed Extensions under the AH home, then the built-ins of the ah-lib
/// chain. `GET /api/v1/extensions` lists from it and the capability registry
/// is built from it, so both see the same connectors.
pub fn served_extension_store() -> InstalledWithBuiltins {
    InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots())
}

/// The capability registry (APR-AREQ7) of a server whose connectors are the
/// `saas-connector` Extensions of `store`: the step capabilities and the
/// connector entries of `specs/Department-SaaS-Connectors.md` § "The
/// connector entries of the registry", with the tiers and trigger operations
/// those connectors give them, and the capability sets of § "Capability sets:
/// families, connectors and tools": every top-level capability with its
/// members, and the connector and tool capabilities the installed connectors
/// derive beneath it
/// ([`ah_extensions::connector_capability::capability_set_registry`]). Policy
/// keys, `GET /api/v1/capabilities` and every resolution of a connector call
/// read this one registry, so each knows every set.
///
/// The connectors are listed exactly as [`connector_catalog`] lists them. A
/// connector whose manifest cannot be read is in the listing's `problems` and
/// contributes nothing; every connector capability is registered whatever
/// connectors are installed. An error is a disagreement between the
/// connector table and the generic layer, a defect the server must not start
/// with: it never falls back to the step capabilities alone, which would
/// refuse every policy key naming a connector operation.
pub fn capability_registry(
    store: &InstalledWithBuiltins,
) -> Result<ah_rest_api_contract::CapabilityRegistry, String> {
    registry_of_listing(&connector_listing(store))
}

/// The `saas-connector` Extensions `store` serves, as [`connector_catalog`]
/// lists them.
fn connector_listing(store: &InstalledWithBuiltins) -> Vec<ExtensionManifest> {
    store
        .layered()
        .list_by_category(ah_extensions::SAAS_CONNECTOR_CATEGORY)
        .entries
        .into_iter()
        .map(|entry| entry.manifest)
        .collect()
}

/// [`capability_registry`] of the connectors `listing`.
fn registry_of_listing(
    listing: &[ExtensionManifest],
) -> Result<ah_rest_api_contract::CapabilityRegistry, String> {
    ah_extensions::connector_capability::capability_set_registry(listing.iter())
}

/// What the registry is derived from, compared to tell whether the store
/// changed: each served connector's manifest, as it was read. A manifest
/// that cannot be encoded counts by its name alone.
fn listing_fingerprint(listing: &[ExtensionManifest]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for manifest in listing {
        manifest.name.hash(&mut hasher);
        serde_json::to_string(manifest).unwrap_or_default().hash(&mut hasher);
    }
    hasher.finish()
}

/// The server's capability registry, kept in step with the Extension store
/// it serves (`specs/Department-SaaS-Connectors.md` § "Capability sets", "How
/// the sets are derived": the server derives the sets "at start [...] and
/// again whenever the store changes, before it serves a call of a changed
/// connector").
///
/// [`Self::refreshed`] lists the served store, and when its connectors differ
/// from those the registry was built from (a connector installed, removed,
/// replaced or upgraded since), rebuilds the registry before answering. The
/// routes that resolve a connector call, the session's effective policy,
/// the capability listing and a policy write read it through
/// [`Self::refreshed`]; a step capability's resolution, which no connector
/// changes, reads [`Self::current`]. A connector installed between the
/// rebuild and a read of its rule (a race) is still unknown to the registry,
/// and its call is refused, not resolved.
///
/// A registry that cannot be rebuilt (the connector table and the generic
/// layer disagree) keeps the last one and logs why: a defect to fix, and
/// the calls of the changed connector stay refused meanwhile.
pub struct ServedCapabilityRegistry {
    state: std::sync::RwLock<ServedState>,
    /// Whether it follows the served store; a fixed registry never changes.
    follows_store: bool,
}

struct ServedState {
    registry: std::sync::Arc<ah_rest_api_contract::CapabilityRegistry>,
    /// The fingerprint of the listing it was built from.
    fingerprint: Option<u64>,
}

impl ServedCapabilityRegistry {
    /// A registry that is never rebuilt: one a caller built itself (a test,
    /// or a process with no store to follow).
    pub fn fixed(registry: ah_rest_api_contract::CapabilityRegistry) -> Self {
        Self {
            state: std::sync::RwLock::new(ServedState {
                registry: std::sync::Arc::new(registry),
                fingerprint: None,
            }),
            follows_store: false,
        }
    }

    /// The registry of the connectors [`served_extension_store`] serves now,
    /// rebuilt by [`Self::refreshed`] when they change.
    pub fn following_served_store() -> Result<Self, String> {
        let listing = connector_listing(&served_extension_store());
        let registry = registry_of_listing(&listing)?;
        Ok(Self {
            state: std::sync::RwLock::new(ServedState {
                registry: std::sync::Arc::new(registry),
                fingerprint: Some(listing_fingerprint(&listing)),
            }),
            follows_store: true,
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, ServedState> {
        // A poisoned lock only means a panic elsewhere; the state is whole.
        self.state.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The registry as last built, without looking at the store.
    pub fn current(&self) -> std::sync::Arc<ah_rest_api_contract::CapabilityRegistry> {
        std::sync::Arc::clone(&self.read().registry)
    }

    /// The registry of the connectors the store serves now: rebuilt first
    /// when they changed since it was built (type docs).
    pub fn refreshed(&self) -> std::sync::Arc<ah_rest_api_contract::CapabilityRegistry> {
        if !self.follows_store {
            return self.current();
        }
        let listing = connector_listing(&served_extension_store());
        let fingerprint = listing_fingerprint(&listing);
        if self.read().fingerprint == Some(fingerprint) {
            return self.current();
        }
        match registry_of_listing(&listing) {
            Ok(registry) => {
                let registry = std::sync::Arc::new(registry);
                let mut state =
                    self.state.write().unwrap_or_else(std::sync::PoisonError::into_inner);
                state.registry = std::sync::Arc::clone(&registry);
                state.fingerprint = Some(fingerprint);
                tracing::info!(
                    "the served connectors changed; the capability registry was rebuilt"
                );
                registry
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "the served connectors changed but the capability registry cannot be \
                     rebuilt; the last one is kept"
                );
                self.current()
            }
        }
    }
}

/// [`ServedCapabilityRegistry::following_served_store`], read off the async
/// runtime (discovering the built-ins reads the ah-lib chain).
pub async fn load_capability_registry() -> anyhow::Result<ServedCapabilityRegistry> {
    tokio::task::spawn_blocking(ServedCapabilityRegistry::following_served_store)
        .await
        .map_err(|error| anyhow::anyhow!("loading the connector capabilities failed: {error}"))?
        .map_err(|error| {
            anyhow::anyhow!("the connector capabilities cannot be registered: {error}")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(toml_text: &str) -> ExtensionManifest {
        toml::from_str(toml_text).expect("manifest parses")
    }

    const HEADER: &str = r#"
name = "c"
version = "1.0.0"
description = "d"
categories = ["saas-connector"]
"#;

    /// A connector's session and executor credentials are listed as written,
    /// each with the shared `ah credentials add` command; a manifest with no
    /// `[connector_policy]` (a preset) lists none.
    #[test]
    fn declared_credentials_carry_the_shared_add_command() {
        let connector = manifest(&format!(
            "{HEADER}[[credentials]]\nname = \"read-key\"\nservice = \"acme\"\nkind = \"api_key\"\nscopes = [\"r\"]\ninject_as = {{ env = \"K\" }}\n\n\
             [[executor_credentials]]\nname = \"write-oauth\"\nservice = \"acme\"\nkind = \"oauth_subscription\"\nscopes = [\"w\"]\ninject_as = {{ env = \"K\" }}\n\n\
             [connector_policy]\ndepartment = \"ops\"\nallowed_egress_hosts = [\"api.acme.example\"]\nread_only_tools = [{{ tool = \"acme.read\", capability = \"ledger.read\" }}]\n"
        ));
        let entry = connector_extension(
            "c",
            &connector,
            &ExtensionSource::Installed(std::path::PathBuf::from("/store/c")),
        );
        assert_eq!(
            entry.credentials,
            [ConnectorDeclaredCredentialNode {
                name: "read-key".into(),
                service: Some("acme".into()),
                kind: "api_key".into(),
                scopes: vec!["r".into()],
                add_command:
                    "ah credentials add --service acme --credential read-key --kind api_key".into(),
            }]
        );
        assert_eq!(entry.executor_credentials.len(), 1);
        assert_eq!(
            entry.executor_credentials[0].add_command,
            connector.executor_credentials[0].add_command(),
            "the catalog prints exactly the workspace hint's command"
        );
        assert_eq!(
            entry.executor_credentials[0].add_command,
            "ah credentials add --service acme --credential write-oauth --kind \
             oauth_subscription --client-id <ID>"
        );

        let preset = manifest(
            "name = \"p\"\nversion = \"1.0.0\"\ndescription = \"d\"\ncategories = [\"department-preset\"]\n",
        );
        let entry = connector_extension(
            "p",
            &preset,
            &ExtensionSource::Installed(std::path::PathBuf::from("/store/p")),
        );
        assert!(entry.credentials.is_empty() && entry.executor_credentials.is_empty());
    }

    /// Both spellings of the server's `--mode` grammar are read; a server
    /// that is not `ah-mcp-connector` is not.
    #[test]
    fn the_mode_argument_is_read_only_from_the_connector_server() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            mode_argument(&args(&["x", "--mode", "read-only"])),
            Some("read-only")
        );
        assert_eq!(
            mode_argument(&args(&["x", "--mode=write-gated"])),
            Some("write-gated")
        );
        assert_eq!(mode_argument(&args(&["x", "--mode"])), None);
        assert_eq!(mode_argument(&args(&["x"])), None);

        let other = manifest(&format!(
            "{HEADER}[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"other\"\nargs = [\"--mode\", \"read-only\"]\n"
        ));
        assert_eq!(access_mode(&other), None);
    }

    /// A literal mode is fixed; an option reference is selectable with the
    /// option's default and enum values; a reference to an undeclared option
    /// has no default and no values.
    #[test]
    fn access_mode_is_fixed_or_selectable() {
        let fixed = manifest(&format!(
            "{HEADER}[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"ah-mcp-connector\"\nargs = [\"x\", \"--mode\", \"read-only\"]\n"
        ));
        assert_eq!(
            access_mode(&fixed),
            Some(ConnectorAccessModeNode {
                default: Some("read-only".into()),
                option: None,
                values: vec!["read-only".into()],
            })
        );

        let selectable = manifest(&format!(
            "{HEADER}[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"ah-mcp-connector\"\nargs = [\"x\", \"--mode\", \"${{options.access_mode}}\"]\n\n[[options]]\nkey = \"access_mode\"\ntype = \"enum\"\nenum = [\"read-only\", \"write-gated\"]\ndefault = \"write-gated\"\n"
        ));
        assert_eq!(
            access_mode(&selectable),
            Some(ConnectorAccessModeNode {
                default: Some("write-gated".into()),
                option: Some("access_mode".into()),
                values: vec!["read-only".into(), "write-gated".into()],
            })
        );

        let dangling = manifest(&format!(
            "{HEADER}[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"ah-mcp-connector\"\nargs = [\"x\", \"--mode=${{options.missing}}\"]\n"
        ));
        assert_eq!(
            access_mode(&dangling),
            Some(ConnectorAccessModeNode {
                default: None,
                option: Some("missing".into()),
                values: vec![],
            })
        );
    }
}
