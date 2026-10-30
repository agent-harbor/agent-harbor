// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC4 integration test: `ah vm build` drives the [`ah_vm_recipe::RecipeDriver`]
//! against a `MockOrchestrator` and exercises the full call sequence
//! (`image_digest` → `create_vm` → `start_vm` → stage `exec`s → `stop_vm` →
//! `finalize_as_image`).

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use ah_cli::vm::recipe::{VmBuildArgs, run_vm_build};
use ah_vm_recipe::MockOrchestrator;
use tempfile::tempdir;

fn write_file(p: &Path, content: &str) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(p).unwrap();
    f.write_all(content.as_bytes()).unwrap();
}

const RECIPE: &str = r#"
[recipe]
name = "smoke"
description = "smoke test"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"

[[stage]]
name = "alpha"
script = "alpha.sh"
user = "admin"

[[stage]]
name = "beta"
script = "beta.sh"
user = "admin"

[output]
tags = ["latest"]
"#;

#[test]
#[serial_test::serial(env)]
fn ah_vm_build_invokes_driver_in_spec_order() {
    let _env = env_snapshot::EnvSnapshot::take();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join(".ah").join("vm-recipe.toml"), RECIPE);
    write_file(
        &root.join(".ah").join("alpha.sh"),
        "#!/bin/sh\necho alpha\n",
    );
    write_file(&root.join(".ah").join("beta.sh"), "#!/bin/sh\necho beta\n");

    // `run_vm_build` puts its work dir under `$XDG_CACHE_HOME/agent-harbor/vm-work`
    // and the driver opens its image cache under
    // `$XDG_CACHE_HOME/agent-harbor/vm-images` (both falling back to
    // `$HOME/.cache`). Neither has another override, so without this the build
    // report and the `index.json` entry land in the developer's real cache:
    // 51 `ah-macos-tahoe-smoke` entries accumulated in one
    // `%LOCALAPPDATA%\agent-harbor\vm-images\index.json` that way, through a
    // user-wide `XDG_CACHE_HOME`. This binary has this one test only, so
    // setting the process environment cannot race another test.
    let cache_home = root.join("cache");
    std::env::set_var("XDG_CACHE_HOME", &cache_home);
    assert!(
        std::path::Path::new(&std::env::var_os("XDG_CACHE_HOME").expect("set")).starts_with(root),
        "the build's cache root must be this test's"
    );

    let mock = Arc::new(MockOrchestrator::new());
    let args = VmBuildArgs {
        recipe: Some(root.join(".ah").join("vm-recipe.toml")),
        backend: None,
        tag: None,
        cache_from: None,
        from_stage: None,
        no_cache: true, // force a fresh build to avoid any pollution from prior runs
        rebuild: false,
        keep_on_failure: false,
        auto: true,
    };

    let out = run_vm_build(mock.clone(), &args, Some(root), false).expect("build runs");
    assert!(out.contains("built image:"), "got:\n{out}");
    assert!(out.contains("stage alpha"), "got:\n{out}");
    assert!(out.contains("stage beta"), "got:\n{out}");

    let calls = mock.calls();
    let pos = |needle: &str| calls.iter().position(|c| c.starts_with(needle));
    assert!(pos("image_digest").is_some(), "image_digest must be called");
    assert!(pos("create_vm") < pos("start_vm"), "create_vm < start_vm");
    assert!(
        pos("start_vm") < pos("stop_vm"),
        "start_vm < stop_vm; calls={calls:?}"
    );
    assert!(
        pos("stop_vm") < pos("finalize_as_image"),
        "stop_vm < finalize_as_image"
    );

    // The guard: the build's own artifacts are in this test's cache, which
    // shows the redirect took effect. Without it they go to the real one.
    let agent_harbor_cache = cache_home.join("agent-harbor");
    let index = agent_harbor_cache.join("vm-images").join("index.json");
    assert!(
        index.is_file(),
        "the image cache index must be written under the test's cache, at {}",
        index.display()
    );
    assert!(
        agent_harbor_cache.join("vm-work").is_dir(),
        "the build work dir must be under the test's cache, at {}",
        agent_harbor_cache.join("vm-work").display()
    );
}
