// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side Extensions materialization — production-completeness verification:
//!
//! * `verify_server_extensions_entitlement_gates_paid` — the REST server
//!   materialization seam (`consume_task_extras`) drives a PAID Extension (one
//!   declaring a `[pricing]` SKU) through the SAME EX9 entitlement gate the local
//!   launch path uses, against the injected [`EntitlementSource`]: it is REFUSED
//!   fail-closed when the org lacks the SKU and MATERIALIZED when the org holds
//!   it. This proves the server no longer uses an always-refuse empty source but
//!   the real injectable seam.
//!
//! * `verify_server_extras_materializes_credentials` — a credential-bearing Extension
//!   (a `secret-ref` option naming a vault credential) is materialized with the
//!   real secret threaded into its `${options.<key>}` artifact via the injected
//!   [`SecretRefResolver`], while the stored org config / database keeps ONLY the
//!   credential reference — never the plaintext secret.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_extensions::InMemoryEntitlementSource;
use ah_extensions::entitlement::{EntitlementDecision, EntitlementSource};
use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_api_contract::ExtensionsRequest;
use ah_rest_server::extensions_consume::{SecretRefResolver, consume_task_extras};

/// A shorthand for the `Arc<dyn EntitlementSource>` the server consumption seam
/// now takes (the executor holds the real source as an `Arc` so its blocking
/// `is_entitled` can be moved off the async worker).
type SharedEntitlement = Arc<dyn EntitlementSource + Send + Sync>;

const ORG: &str = "22222222-2222-2222-2222-222222222222";

/// The configuration scope of a session of `ORG` with no team and no
/// workspace: only the organization's database layer applies.
static ORG_SCOPE: std::sync::LazyLock<ah_local_db::SessionConfigScope> =
    std::sync::LazyLock::new(|| ah_local_db::SessionConfigScope {
        org_id: ORG.to_string(),
        team_id: None,
        workspace_uid: None,
        repo_key: None,
    });
const PAID_SKU: &str = "extra-figma-pro";

/// Write a PAID skill-only Extension `name` declaring `[pricing]` sku `sku`.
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

/// Write an Extension `name` whose skill interpolates a `secret-ref` option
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

/// Seed the org `extensions` fragment `document` (the merged EX11 key model the
/// resolver reads).
async fn seed_fragment(db: &Database, document: serde_json::Value) {
    let store_fragments = ConfigFragmentsStore::new(db.pool());
    store_fragments
        .upsert_fragment(
            ORG,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("seed extras fragment");
}

#[tokio::test]
async fn verify_server_extensions_entitlement_gates_paid() {
    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    std::fs::create_dir_all(&store_root).unwrap();
    write_paid_extra(&store_root, "figma-pro", PAID_SKU);

    let db = Database::open_in_memory().await.expect("db");
    // Enable the paid Extension in the org fragment.
    seed_fragment(
        &db,
        serde_json::json!({ "extensions": { "figma-pro": { "enabled": true } } }),
    )
    .await;

    let request = ExtensionsRequest::default();
    let store = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    // (1) The org does NOT hold the SKU: the empty source refuses fail-closed.
    let workspace_refused = tmp.path().join("ws-refused");
    std::fs::create_dir_all(&workspace_refused).unwrap();
    let deny: SharedEntitlement = Arc::new(InMemoryEntitlementSource::new());
    let refused = consume_task_extras(
        &db,
        &ORG_SCOPE,
        &request,
        &store,
        agent,
        &version,
        &workspace_refused,
        &deny,
        None,
    )
    .await;
    let err = refused.expect_err("a paid Extension the org is not entitled to must be REFUSED");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("entitlement gate") && msg.contains("fail-closed"),
        "the refusal must be the fail-closed entitlement gate, got: {msg}"
    );
    // Nothing materialized on refusal.
    assert!(
        files_containing(&workspace_refused, "marker-figma-pro").is_empty(),
        "a refused paid Extension must materialize NO artifacts"
    );

    // (2) The org HOLDS the SKU: the paid Extension clears the gate and materializes.
    let workspace_ok = tmp.path().join("ws-ok");
    std::fs::create_dir_all(&workspace_ok).unwrap();
    let grant: SharedEntitlement = Arc::new(InMemoryEntitlementSource::new().grant(ORG, PAID_SKU));
    let consumed = consume_task_extras(
        &db,
        &ORG_SCOPE,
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
        "the entitled paid Extension must be in the effective set, got: {:?}",
        consumed.session_extras
    );
    assert!(
        !consumed.artifacts.is_empty(),
        "the entitled paid Extension must materialize native artifacts"
    );
    assert!(
        !files_containing(&workspace_ok, "marker-figma-pro").is_empty(),
        "the entitled paid Extension's skill must be materialized"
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
    // Enable the Extension and store the `secret-ref` option value as the REFERENCE.
    seed_fragment(
        &db,
        serde_json::json!({
            "extensions": {
                "credmcp": {
                    "enabled": true,
                    "options": { "api_key": reference }
                }
            }
        }),
    )
    .await;

    let request = ExtensionsRequest::default();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let entitlement: SharedEntitlement = Arc::new(InMemoryEntitlementSource::new());
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    let resolver = FakeVaultResolver {
        map: HashMap::from([(reference.to_string(), secret.to_string())]),
    };

    let consumed = consume_task_extras(
        &db,
        &ORG_SCOPE,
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
        "the credential-bearing Extension must be in the effective set, got: {:?}",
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
            ah_extensions::fragment::FRAGMENT_NAME,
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

/// An [`EntitlementSource`] whose `is_entitled` sleeps for `delay` — a stand-in
/// for the production source's blocking HTTP round-trip — while recording the
/// peak number of *simultaneous* in-flight lookups. If the server ran these
/// synchronously on the async workers they would serialize (peak concurrency
/// bounded by the worker count); running them off the worker on the blocking pool
/// lets all of them be in flight at once.
struct SlowEntitlementSource {
    delay: Duration,
    granted: HashSet<(String, String)>,
    in_flight: Arc<AtomicUsize>,
    peak_in_flight: Arc<AtomicUsize>,
}

impl EntitlementSource for SlowEntitlementSource {
    fn is_entitled(&self, org: &str, sku: &str) -> anyhow::Result<EntitlementDecision> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_in_flight.fetch_max(now, Ordering::SeqCst);
        // The blocking round-trip stand-in (the real source blocks on `ureq`).
        std::thread::sleep(self.delay);
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if self.granted.contains(&(org.to_string(), sku.to_string())) {
            Ok(EntitlementDecision::Entitled)
        } else {
            Ok(EntitlementDecision::NotEntitled {
                reason: "test: not granted".to_string(),
            })
        }
    }
}

/// **The regression guard for the runtime-starvation bug.** The paid-Extension
/// entitlement check performs a BLOCKING call; the server must run it OFF the
/// async worker (on the blocking pool) so that K concurrent paid-Extension task
/// creations do NOT pin K async workers.
///
/// We drive K concurrent `consume_task_extras` resolutions of a paid Extension
/// through a [`SlowEntitlementSource`] whose `is_entitled` blocks for 300ms, on a
/// 2-worker runtime, and assert:
///
/// 1. **Parallelism** — the peak simultaneous in-flight lookup count exceeds the
///    worker count (they ran on the blocking pool, not serialized on 2 workers),
///    and the total wall-time is far under the `K × delay` a serialized run would
///    take.
/// 2. **The workers stay free** — a trivial concurrent async task (a 1ms-sleep
///    loop) keeps making progress while the blocking lookups are in flight.
/// 3. **Fail-closed is preserved** — an unentitled paid Extension is still refused,
///    and an entitled one still materializes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verify_paid_entitlement_check_does_not_block_the_runtime() {
    const K: usize = 8;
    const WORKERS: usize = 2;
    let delay = Duration::from_millis(300);

    let tmp = tempfile::tempdir().unwrap();
    let store_root = tmp.path().join("store");
    std::fs::create_dir_all(&store_root).unwrap();
    write_paid_extra(&store_root, "figma-pro", PAID_SKU);

    let db = Database::open_in_memory().await.expect("db");
    seed_fragment(
        &db,
        serde_json::json!({ "extensions": { "figma-pro": { "enabled": true } } }),
    )
    .await;

    let request = ExtensionsRequest::default();
    let store = ah_extensions::store::DirExtensionStore::new(vec![store_root.clone()]);
    let agent = AgentSoftware::Claude;
    let version = agent.extra_translation_capability().verified_version.to_string();

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let entitled: SharedEntitlement = Arc::new(SlowEntitlementSource {
        delay,
        granted: HashSet::from([(ORG.to_string(), PAID_SKU.to_string())]),
        in_flight: Arc::clone(&in_flight),
        peak_in_flight: Arc::clone(&peak_in_flight),
    });

    // A trivial concurrent async task: it must keep ticking while the blocking
    // entitlement lookups are in flight (proving no async worker is blocked).
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ticks = Arc::new(AtomicUsize::new(0));
    let progress = {
        let stop = Arc::clone(&stop);
        let ticks = Arc::clone(&ticks);
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(1)).await;
                ticks.fetch_add(1, Ordering::SeqCst);
            }
        })
    };

    // K concurrent paid-Extension resolutions. `join_all` polls them concurrently on
    // this task; each hits its `spawn_blocking` entitlement lookup and yields, so
    // all K blocking lookups run on the blocking pool at once.
    let workspaces: Vec<PathBuf> = (0..K)
        .map(|i| {
            let ws = tmp.path().join(format!("ws-{i}"));
            std::fs::create_dir_all(&ws).unwrap();
            ws
        })
        .collect();

    let start = Instant::now();
    let results = futures::future::join_all(workspaces.iter().map(|ws| {
        consume_task_extras(
            &db, &ORG_SCOPE, &request, &store, agent, &version, ws, &entitled, None,
        )
    }))
    .await;
    let elapsed = start.elapsed();

    let ticks_during = ticks.load(Ordering::SeqCst);
    stop.store(true, Ordering::SeqCst);
    let _ = progress.await;

    // (1) Parallelism: the blocking lookups ran simultaneously on the blocking
    // pool — more than the async-worker count were in flight at once.
    let peak = peak_in_flight.load(Ordering::SeqCst);
    assert!(
        peak > WORKERS,
        "expected the blocking entitlement lookups to run in parallel on the blocking pool \
         (peak simultaneous in-flight > {WORKERS} workers), but peak was {peak}: they serialized \
         on the async workers"
    );
    // ...and the wall-time is far below a serialized `K × delay` run.
    let serialized_floor = delay * (K as u32) / (WORKERS as u32); // 8*300/2 = 1200ms
    assert!(
        elapsed < serialized_floor,
        "total wall-time {elapsed:?} should be far under the serialized floor {serialized_floor:?} \
         (a blocked-on-worker run would take at least that long)"
    );

    // (2) The async workers stayed free: the trivial task kept making progress
    // while the ~300ms of blocking lookups were in flight.
    assert!(
        ticks_during > 0,
        "the trivial concurrent async task made NO progress while the entitlement lookups were in \
         flight — an async worker was blocked"
    );

    // (3) Fail-closed preserved: every entitled paid resolution materialized.
    for (i, result) in results.into_iter().enumerate() {
        let consumed = result
            .unwrap_or_else(|e| panic!("consume #{i} failed: {e:#}"))
            .expect("a non-empty effective set");
        assert!(
            consumed.session_extras.contains(&"figma-pro".to_string()),
            "the entitled paid Extension must be in the effective set for #{i}"
        );
    }

    // And an UNENTITLED paid Extension is still REFUSED fail-closed (same slow source,
    // different org that holds no grant).
    let deny_in_flight = Arc::new(AtomicUsize::new(0));
    let deny_peak = Arc::new(AtomicUsize::new(0));
    let deny: SharedEntitlement = Arc::new(SlowEntitlementSource {
        delay: Duration::from_millis(1),
        granted: HashSet::new(),
        in_flight: deny_in_flight,
        peak_in_flight: deny_peak,
    });
    let ws_deny = tmp.path().join("ws-deny");
    std::fs::create_dir_all(&ws_deny).unwrap();
    let refused = consume_task_extras(
        &db, &ORG_SCOPE, &request, &store, agent, &version, &ws_deny, &deny, None,
    )
    .await;
    let err = refused.expect_err("an unentitled paid Extension must be refused fail-closed");
    assert!(
        format!("{err:#}").contains("entitlement gate"),
        "the refusal must be the fail-closed entitlement gate"
    );
}
