// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The container build copies the files a recipe names only from beneath its
//! checkout and refuses links on the way (`specs/Project-VM-Recipes.md`
//! § "Secret + host-file hygiene"). A path that passed the gate and was then
//! swapped for a link, or whose parent folder was, is never copied into the
//! build context. `render_only` assembles the context without a runtime; the
//! live counterpart is `outside_refusal_podman_live.rs`. No mocks.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use ah_vm_recipe::{DockerBuildOptions, Recipe, build_devcontainer_image};

const MARKER: &[u8] = b"outside-marker-7f3a";

const RECIPE: &str = r#"
[recipe]
name = "copy-gate"
description = "copy refuses links"
output_image_pattern = "copy-gate"

[base]
kind = "devcontainer"
image = "debian:12-slim"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "root"

[[stage.host_file]]
source = "helpers/sub/tool.sh"
dest = "/tmp/ah-vm-build/tool.sh"
mode = "0755"

[output]
tags = ["latest"]
"#;

struct Layout {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let (root, outside) = (base.join("checkout"), base.join("outside"));
    // `.hg` marks the checkout wherever the temporary directory lies.
    std::fs::create_dir_all(root.join(".hg")).unwrap();
    std::fs::create_dir_all(root.join("stages")).unwrap();
    std::fs::create_dir_all(root.join("helpers/sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("stages/bootstrap.sh"), "#!/bin/sh\ntrue\n").unwrap();
    std::fs::write(root.join("helpers/sub/tool.sh"), "inside\n").unwrap();
    std::fs::write(outside.join("tool.sh"), MARKER).unwrap();
    std::fs::write(outside.join("bootstrap.sh"), MARKER).unwrap();
    Layout {
        _tmp: tmp,
        root,
        outside,
    }
}

fn render(root: &Path, context: &Path) -> Result<(), String> {
    let recipe = Recipe::from_str(RECIPE).unwrap();
    build_devcontainer_image(
        &recipe,
        root,
        "copy-gate:latest",
        &DockerBuildOptions {
            build_context_dir: Some(context.to_path_buf()),
            render_only: true,
            ..Default::default()
        },
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn context_holds_marker(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            context_holds_marker(&path)
        } else if meta.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            bytes.windows(MARKER.len()).any(|w| w == MARKER)
        } else {
            false
        }
    })
}

/// The swaps a process writing to the checkout could make after the gate.
fn swap(l: &Layout, which: &str) {
    use std::os::unix::fs::symlink;
    match which {
        "file" => {
            std::fs::remove_file(l.root.join("helpers/sub/tool.sh")).unwrap();
            symlink(
                l.outside.join("tool.sh"),
                l.root.join("helpers/sub/tool.sh"),
            )
            .unwrap();
        }
        "parent-folder" => {
            std::fs::rename(l.root.join("helpers/sub"), l.root.join("helpers/sub.orig")).unwrap();
            symlink(&l.outside, l.root.join("helpers/sub")).unwrap();
        }
        "inside-link" => {
            // A link that stays inside is refused too: the copy follows none.
            std::fs::rename(
                l.root.join("helpers/sub/tool.sh"),
                l.root.join("helpers/t.sh"),
            )
            .unwrap();
            symlink("../t.sh", l.root.join("helpers/sub/tool.sh")).unwrap();
        }
        "stage-script" => {
            std::fs::remove_file(l.root.join("stages/bootstrap.sh")).unwrap();
            symlink(
                l.outside.join("bootstrap.sh"),
                l.root.join("stages/bootstrap.sh"),
            )
            .unwrap();
        }
        other => unreachable!("{other}"),
    }
}

// Falsifying mutation: copy host files and stage scripts with
// `std::fs::copy(root.join(path))` again (or open the parents following
// links). The swapped file's outside bytes then appear in the context.
#[test]
fn a_path_swapped_for_a_link_after_the_gate_is_not_copied() {
    for which in ["file", "parent-folder", "inside-link", "stage-script"] {
        let l = layout();
        swap(&l, which);
        let context = tempfile::tempdir().unwrap();
        let error = render(&l.root, context.path()).expect_err(which);
        assert!(
            error.contains("link"),
            "{which}: the refusal names the link: {error}"
        );
        assert!(
            !context_holds_marker(context.path()),
            "{which}: outside bytes copied"
        );
    }
}

// Falsifying mutation: refuse absolute sources only at the gate. The
// library's copy must refuse them as well, since it has other callers.
#[test]
fn an_outside_source_is_refused_by_the_copy_itself() {
    let l = layout();
    let recipe = RECIPE.replace(
        "source = \"helpers/sub/tool.sh\"",
        &format!("source = \"{}\"", l.outside.join("tool.sh").display()),
    );
    let context = tempfile::tempdir().unwrap();
    let error = build_devcontainer_image(
        &Recipe::from_str(&recipe).unwrap(),
        &l.root,
        "copy-gate:latest",
        &DockerBuildOptions {
            build_context_dir: Some(context.path().to_path_buf()),
            render_only: true,
            ..Default::default()
        },
    )
    .map(|_| ())
    .expect_err("outside source");
    assert!(
        error.to_string().contains("outside the checkout"),
        "{error}"
    );
    assert!(!context_holds_marker(context.path()));
}

// In a root git does not take for a repository, a `.git` file pointing
// outside is refused, not copied. Falsifying mutation: drop
// `refuse_git_metadata_outside` from the fallback context copy.
#[test]
fn a_git_file_pointing_outside_is_not_copied() {
    let l = layout();
    let gitdir = l.outside.join("gitdir");
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(gitdir.join("config"), MARKER).unwrap();
    std::fs::write(gitdir.join("HEAD"), MARKER).unwrap();
    std::fs::write(
        l.root.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    // A sibling Dockerfile makes the build copy the recipe root.
    std::fs::write(l.root.join("Dockerfile"), "FROM debian:12-slim\n").unwrap();
    let context = tempfile::tempdir().unwrap();
    let error = render(&l.root, context.path()).expect_err("outside gitdir");
    assert!(error.contains("outside the checkout"), "{error}");
    assert!(!context_holds_marker(context.path()));
}

// Negative control for both tests above: with no swap the same recipe renders
// and its host file is in the context. Falsifying mutation: refuse every
// host file; this fails.
#[test]
fn negative_control_an_inside_host_file_is_copied() {
    let l = layout();
    let context = tempfile::tempdir().unwrap();
    render(&l.root, context.path()).expect("inside references render");
    let copied = context.path().join("_ah_host_files/bootstrap/0/tool.sh");
    assert_eq!(std::fs::read(copied).unwrap(), b"inside\n");
}
