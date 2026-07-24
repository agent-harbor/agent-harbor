// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side Extras materialization — production-completeness verification:
//!
//! * `verify_server_extras_entitlement_gates_paid` — the REST server
//!   materialization seam (`consume_task_extras`) drives a PAID Extra (one
//!   declaring a `[pricing]` SKU) through the SAME EX9 entitlement gate the local
//!   launch path uses, against the injected [`EntitlementSource`]: it is REFUSED
//!   fail-closed when the org lacks the SKU and MATERIALIZED when the org holds
//!   it. This proves the server no longer uses an always-refuse empty source but
//!   the real injectable seam.
//!
//! * `verify_server_extras_materializes_credentials` — a credential-bearing Extra
//!   (a `secret-ref` option naming a vault credential) is materialized with the
//!   real secret threaded into its `${options.<key>}` artifact via the injected
//!   [`SecretRefResolver`], while the stored org config / database keeps ONLY the
//!   credential reference — never the plaintext secret.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_extras::InMemoryEntitlementSource;
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::ExtrasRequest;
use ah_rest_server::extras_consume::{SecretRefResolver, consume_task_extras};

const ORG: &str = "22222222-2222-2222-2222-222222222222";
const PAID_SKU: &str = "extra-figma-pro";

/// Write a PAID skill-only Extra `name` declaring `[pricing]` sku `sku`.
fn write_paid_extra(root: &Path, name: &str, sku: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n\
             [pricing]\nsku = \"{sku}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nmarker-{name}\n"),
    )
    .unwrap();
}

/// Write an Extra `name` whose skill interpolates a `secret-ref` option
/// `api_key`, so a resolved secret is observable in the materialized artifact.
fn write_secret_ref_extra(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} helper\"\n\
             [[skills]]\npath = \"SKILL.md\"\n\
             [[options]]\nkey = \"api_key\"\ntype = \"secret-ref\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\napi-key = ${{options.api_key}}\n"),
    )
    .unwrap();
}

/// Recursively collect every file under `root` whose contents contain `needle`.
fn files_containing(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read_to_string(&path).map(|c| c.contains(needle)).unwrap_or(false) {
                out.push(path);
            }
        }
    }
    out
}

/// Seed the org `extras` fragment `document` (the merged EX11 key model the
/// resolver reads).
async fn seed_fragment(db: &Database, document: serde_json::Value) {
    let store_fragments = ConfigFragmentsStore::new(db.pool());
    store_fragments
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extras::fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed extras fragment");
}

#[tokio::test]
async fn verify_server_extras_entitlement_gates_paid() {
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    std::fs::create_dir_all(&store_root).unwrap();
    write_paid_extra(&store_root, "figma-pro", PAID_SKU);

    let db = Database::open_in_memory().await.expect("db");
    // Enable the paid Extra in the org fragment.
    seed_fragment(
        &db,
        serde_json::json!({ "extras": { "figma-pro": { "enabled": true } } }),
    )
    .await;

    let request = ExtrasRequest::default();
    let store = ah_extras::store::DirExtraStore::new(vec![store_root.clone()]);
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    // (1) The org does NOT hold the SKU: the empty source refuses fail-closed.
    let workspace_refused = tmp.path().join("ws-refused");
    std::fs::create_dir_all(&workspace_refused).unwrap();
    let deny = InMemoryEntitlementSource::new();
    let refused = consume_task_extras(
        &db,
        ORG,
        &request,
        &store,
        agent,
        &version,
        &workspace_refused,
        &deny,
        None,
    )
    .await;
    let err = refused.expect_err("a paid Extra the org is not entitled to must be REFUSED");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("entitlement gate") && msg.contains("fail-closed"),
        "the refusal must be the fail-closed entitlement gate, got: {msg}"
    );
    // Nothing materialized on refusal.
    assert!(
        files_containing(&workspace_refused, "marker-figma-pro").is_empty(),
        "a refused paid Extra must materialize NO artifacts"
    );

    // (2) The org HOLDS the SKU: the paid Extra clears the gate and materializes.
    let workspace_ok = tmp.path().join("ws-ok");
    std::fs::create_dir_all(&workspace_ok).unwrap();
    let grant = InMemoryEntitlementSource::new().grant(ORG, PAID_SKU);
    let consumed = consume_task_extras(
        &db,
        ORG,
        &request,
        &store,
        agent,
        &version,
        &workspace_ok,
        &grant,
        None,
    )
    .await
    .expect("consume task extras")
    .expect("a non-empty effective set");
    assert!(
        consumed.session_extras.contains(&"figma-pro".to_string()),
        "the entitled paid Extra must be in the effective set, got: {:?}",
        consumed.session_extras
    );
    assert!(
        !consumed.artifacts.is_empty(),
        "the entitled paid Extra must materialize native artifacts"
    );
    assert!(
        !files_containing(&workspace_ok, "marker-figma-pro").is_empty(),
        "the entitled paid Extra's skill must be materialized"
    );
}

/// A deterministic in-memory [`SecretRefResolver`] mapping a credential reference
/// name to its secret value — the test double for the future executor-side team
/// vault.
struct FakeVaultResolver {
    map: HashMap<String, String>,
}

impl SecretRefResolver for FakeVaultResolver {
    fn resolve(&self, reference: &str) -> anyhow::Result<Option<String>> {
        Ok(self.map.get(reference).cloned())
    }
}

#[tokio::test]
async fn verify_server_extras_materializes_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    std::fs::create_dir_all(&store_root).unwrap();
    write_secret_ref_extra(&store_root, "credmcp");

    let reference = "team-figma-key"; // the stored `secret-ref` value (never the secret)
    let secret = "sk-REAL-SECRET-42"; // the vault value the resolver returns

    let db = Database::open_in_memory().await.expect("db");
    // Enable the Extra and store the `secret-ref` option value as the REFERENCE.
    seed_fragment(
        &db,
        serde_json::json!({
            "extras": {
                "credmcp": {
                    "enabled": true,
                    "options": { "api_key": reference }
                }
            }
        }),
    )
    .await;

    let request = ExtrasRequest::default();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = ah_extras::store::DirExtraStore::new(vec![store_root.clone()]);
    let entitlement = InMemoryEntitlementSource::new();
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    let resolver = FakeVaultResolver {
        map: HashMap::from([(reference.to_string(), secret.to_string())]),
    };

    let consumed = consume_task_extras(
        &db,
        ORG,
        &request,
        &store,
        agent,
        &version,
        &workspace,
        &entitlement,
        Some(&resolver),
    )
    .await
    .expect("consume task extras")
    .expect("a non-empty effective set");

    assert!(
        consumed.session_extras.contains(&"credmcp".to_string()),
        "the credential-bearing Extra must be in the effective set, got: {:?}",
        consumed.session_extras
    );

    // The RESOLVED secret reaches the materialized skill artifact.
    assert!(
        !files_containing(&workspace, &format!("api-key = {secret}")).is_empty(),
        "the resolved vault secret must be threaded into the materialized artifact"
    );
    // The credential REFERENCE must NOT survive into the materialized artifact,
    // and the plaintext secret must NEVER be written into the org config / DB.
    assert!(
        files_containing(&workspace, reference).is_empty(),
        "the unresolved credential reference must NOT appear in a materialized artifact"
    );

    // The stored org fragment keeps ONLY the reference — never the plaintext.
    let store_fragments = ConfigFragmentsStore::new(db.pool());
    let stored = store_fragments
        .get_fragment(
            ORG,
            FragmentScope::Org,
            "",
            ah_extras::fragment::FRAGMENT_NAME,
        )
        .await
        .expect("read fragment")
        .expect("fragment present");
    let stored_text = serde_json::to_string(&stored.document).unwrap();
    assert!(
        stored_text.contains(reference),
        "the stored fragment must keep the credential reference"
    );
    assert!(
        !stored_text.contains(secret),
        "the plaintext secret must NEVER be stored in the org config / database"
    );
}
