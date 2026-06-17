// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC4 integration test: `ah vm build` drives the [`ah_vm_recipe::RecipeDriver`]
//! against a `MockOrchestrator` and exercises the full call sequence
//! (`image_digest` → `create_vm` → `start_vm` → stage `exec`s → `stop_vm` →
//! `finalize_as_image`).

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
fn ah_vm_build_invokes_driver_in_spec_order() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    write_file(&root.join(".ah").join("vm-recipe.toml"), RECIPE);
    write_file(
        &root.join(".ah").join("alpha.sh"),
        "#!/bin/sh\necho alpha\n",
    );
    write_file(&root.join(".ah").join("beta.sh"), "#!/bin/sh\necho beta\n");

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
}
