// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// SC5 deliverable: the repo's `.ah/vm-recipe.toml` is a real file and
// parses cleanly through the SC4 `ah-vm-recipe` crate.
//
// Spec: AH-Server-Consolidation.plan.org §SC5 (test name
// `agent_harbor_recipe_parses_and_keys`).
//
// The check is intentionally narrow: parse + key-stability + a couple
// of structural assertions that pin the recipe to the spec's
// agent-harbor example shape. Live-build coverage lives in
// `crates/ah-harness-vm/tests/dogfood_recipe_e2e.rs` (gated behind
// `feature = "real-tart"`).

use std::path::PathBuf;

use ah_vm_recipe::{CacheInputs, ExprContext, Recipe, compute_cache_key};

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR points at crates/ah-vm-recipe/; walk up two
    // levels to reach the workspace root.
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p
}

#[test]
fn agent_harbor_recipe_parses_and_keys() {
    let repo = repo_root();
    let recipe_path = repo.join(".ah").join("vm-recipe.toml");
    assert!(
        recipe_path.exists(),
        "expected .ah/vm-recipe.toml at {}",
        recipe_path.display()
    );

    let bytes = std::fs::read(&recipe_path).expect("read recipe");
    let text = std::str::from_utf8(&bytes).expect("recipe is utf-8");
    let recipe = Recipe::from_str(text).expect("recipe parses");

    // Pin the spec-aligned shape: name, family, output template, first
    // stage's invariants. Done this way (vs deep-equal) so a recipe
    // author can extend the file without touching the test.
    assert_eq!(recipe.recipe.name, "agent-harbor");
    assert_eq!(recipe.base.family, "macos-tahoe");
    assert_eq!(recipe.recipe.output_image_pattern, "ah-{family}-{project}");
    assert!(
        !recipe.stages.is_empty(),
        "recipe must declare at least one stage"
    );
    let bootstrap = &recipe.stages[0];
    assert_eq!(bootstrap.name, "bootstrap-from-host-share");
    assert_eq!(
        bootstrap.script,
        "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"
    );
    assert_eq!(bootstrap.user.as_deref(), Some("admin"));
    assert!(
        bootstrap
            .cache_key_inputs
            .iter()
            .any(|g| g == "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"),
        "stage script path MUST appear in cache_key_inputs so edits invalidate the cache"
    );
    assert!(
        bootstrap.shares.iter().any(|s| s.host == "." && s.tag == "host-ah"),
        "bootstrap stage must mount the repo root at tag=host-ah"
    );
    assert!(
        recipe.output.tags.iter().any(|t| t == "latest"),
        "output.tags must include 'latest'"
    );
}

#[test]
fn agent_harbor_recipe_cache_key_is_stable() {
    let repo = repo_root();
    let recipe_path = repo.join(".ah").join("vm-recipe.toml");
    let bytes = std::fs::read(&recipe_path).expect("read recipe");
    let text = std::str::from_utf8(&bytes).expect("recipe is utf-8");
    let recipe = Recipe::from_str(text).expect("recipe parses");

    let ctx = ExprContext {
        platform: "macos".into(),
        family: "macos-tahoe".into(),
        arch: "aarch64".into(),
        backend: "tart".into(),
    };
    let inputs = CacheInputs {
        recipe: &recipe,
        recipe_toml_bytes: &bytes,
        base_image_digest: "sha256:base-digest-fixture",
        recipe_root: &repo,
        ah_self_digest: "sha256:ah-self-digest-fixture",
        arch: "aarch64",
        backend: "tart",
        expr_context: &ctx,
    };

    let k1 = compute_cache_key(&inputs).expect("compute key #1");
    let k2 = compute_cache_key(&inputs).expect("compute key #2");
    assert_eq!(k1, k2, "cache key must be stable across runs");
    assert_eq!(k1.len(), 64, "cache key is a hex sha256");
}
