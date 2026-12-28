// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The copy-side refusal against a real container runtime: rootless podman
//! with its own storage folder, building with no network. Only the base image
//! pull uses the network. The test removes only the storage it created. On a
//! host without podman it fails with "not run here"; it never passes there.
//! No mocks.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput;
use ah_vm_recipe::{DockerBuildOptions, Recipe, build_devcontainer_image};

const BASE: &str = "docker.io/library/debian:12-slim";
const MARKER: &[u8] = b"outside-marker-7f3a";

fn recipe(source: &str) -> Recipe {
    Recipe::from_str(&format!(
        r#"
[recipe]
name = "copy-gate-live"
description = "copy refuses links, live"
output_image_pattern = "copy-gate-live"

[base]
kind = "devcontainer"
image = "{BASE}"
family = "linux-debian-12"

[[stage]]
name = "bootstrap"
script = "stages/bootstrap.sh"
user = "root"

[[stage.host_file]]
source = "{source}"
dest = "/tmp/ah-vm-build/tool.sh"
mode = "0755"

[output]
tags = ["latest"]
"#
    ))
    .unwrap()
}

struct Podman {
    storage: tempfile::TempDir,
    wrapper: PathBuf,
    log: PathBuf,
}

impl Podman {
    fn new() -> Self {
        let found = Command::new("podman")
            .arg("--version")
            .stdin(Stdio::null())
            .reliable_output()
            .is_ok_and(|o| o.status.success());
        assert!(found, "not run here: podman is not installed");
        let storage = tempfile::tempdir().unwrap();
        let s = storage.path();
        let log = s.join("calls.log");
        let wrapper = s.join("podman-own-storage");
        let flags = format!(
            "--root '{}' --runroot '{}' --storage-driver vfs",
            s.join("root").display(),
            s.join("run").display()
        );
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho \"$1\" >> '{log}'\nif [ \"$1\" = build ]; then shift; \
                 exec podman {flags} build --network=none \"$@\"; fi\nexec podman {flags} \"$@\"\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let podman = Self {
            storage,
            wrapper,
            log,
        };
        assert!(
            podman.run(&["pull", "-q", BASE]).status.success(),
            "pull {BASE}"
        );
        std::fs::remove_file(&podman.log).unwrap();
        podman
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(&self.wrapper)
            .args(args)
            .stdin(Stdio::null())
            .reliable_output()
            .unwrap()
    }

    fn builds(&self) -> usize {
        let calls = std::fs::read_to_string(&self.log).unwrap_or_default();
        calls.lines().filter(|l| *l == "build").count()
    }

    fn build(&self, root: &Path, source: &str) -> Result<(), String> {
        let context = self.storage.path().join("context");
        build_devcontainer_image(
            &recipe(source),
            root,
            "copy-gate-live:latest",
            &DockerBuildOptions {
                build_context_dir: Some(context),
                runtime_bin: Some(self.wrapper.display().to_string()),
                no_cache: true,
                ..Default::default()
            },
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
}

impl Drop for Podman {
    fn drop(&mut self) {
        // Only this test's own storage folders: their layers belong to the
        // user namespace's ids, so they are removed inside it.
        let s = self.storage.path();
        let _ = Command::new("podman")
            .arg("unshare")
            .arg("rm")
            .arg("-rf")
            .arg(s.join("root"))
            .arg(s.join("run"))
            .stdin(Stdio::null())
            .reliable_output();
    }
}

fn checkout(base: &Path) -> (PathBuf, PathBuf) {
    let (root, outside) = (base.join("checkout"), base.join("outside"));
    // `.hg` marks the checkout wherever the temporary directory lies.
    std::fs::create_dir_all(root.join(".hg")).unwrap();
    std::fs::create_dir_all(root.join("stages")).unwrap();
    std::fs::create_dir_all(root.join("helpers/sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("stages/bootstrap.sh"), "#!/bin/sh\ntrue\n").unwrap();
    std::fs::write(root.join("helpers/sub/tool.sh"), "inside\n").unwrap();
    std::fs::write(outside.join("tool.sh"), MARKER).unwrap();
    (root, outside)
}

// One test, so the base image is pulled once. The negative control runs
// first and proves the wrapper, the storage and the build work. Falsifying
// mutations: copy host files with `std::fs::copy` (the swapped folder's
// outside bytes are built into the image), or drop the copy's outside check
// (the absolute source is built in).
#[test]
fn podman_builds_inside_references_and_never_copies_outside_ones() {
    let podman = Podman::new();
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let (root, outside) = checkout(&base);

    podman.build(&root, "helpers/sub/tool.sh").expect("negative control builds");
    assert_eq!(podman.builds(), 1, "the runtime ran once");
    let out = podman.run(&[
        "run",
        "--rm",
        "--network=none",
        "copy-gate-live:latest",
        "cat",
        "/tmp/ah-vm-build/tool.sh",
    ]);
    assert_eq!(
        out.stdout,
        b"inside\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    std::fs::rename(root.join("helpers/sub"), root.join("helpers/sub.orig")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("helpers/sub")).unwrap();
    podman.build(&root, "helpers/sub/tool.sh").expect_err("swapped parent folder");

    let absolute = outside.join("tool.sh").display().to_string();
    podman.build(&root, &absolute).expect_err("outside source");
    assert_eq!(podman.builds(), 1, "no runtime build for a refused copy");
}
