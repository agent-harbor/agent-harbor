// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah implement` and the Manager heartbeat run this ah's own loop driver,
//! never a `packages/loop-driver` in the working directory or a directory above
//! it (`specs/Graph-Workflows.md` § "Which scripts run").
//!
//! Each case lays out a package (an ah-lib with `packages/loop-driver` beside
//! it, named by `AH_LIB_DIR` as a package launcher does) and plants a driver
//! under the same name in the checkout or in the directory above it. Every
//! driver is a script that leaves a marker file when it runs. The real `ah`
//! test binary then runs in the checkout. Nothing is mocked. Requires `node`
//! and `git` on `PATH` (the dev shell provides them).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput as _;

/// One milestone, with the backlog strategy chosen on the command line, so
/// `ah implement` keeps its native loop driver.
const MILESTONES: &str = r#"#+TITLE: Loop driver probe

* Milestones

** M1: Probe
   :PROPERTIES:
   :status: planned
   :depends_on:
   :complexity: small
   :END:

*** Deliverables
    - [ ] Probe
"#;

struct Layout {
    _dir: tempfile::TempDir,
    root: PathBuf,
    checkout: PathBuf,
    packaged_ah_lib: PathBuf,
    markers: PathBuf,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create dirs");
    std::fs::write(path, text).expect("write");
}

/// A loop driver at `dir` (its `dist/cli.js`) that records `marker`.
fn driver(dir: &Path, markers: &Path, marker: &str) {
    write(
        &dir.join("dist/cli.js"),
        &format!(
            "require('fs').writeFileSync({:?}, '');\n",
            markers.join(marker).to_str().expect("utf-8 temp path")
        ),
    );
}

/// A package whose ah-lib (the real one's entries, linked) has this ah's own
/// loop driver beside it, and a checkout at `checkout_rel` under the root.
fn layout(checkout_rel: &str) -> Layout {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let markers = root.join("markers");
    std::fs::create_dir_all(&markers).expect("markers");
    let share = root.join("package/share/agent-harbor");
    let packaged_ah_lib = share.join("ah-lib");
    let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib");
    std::fs::create_dir_all(&packaged_ah_lib).expect("ah-lib dir");
    for entry in std::fs::read_dir(&real).expect("read the real ah-lib") {
        let entry = entry.expect("an ah-lib entry");
        std::os::unix::fs::symlink(entry.path(), packaged_ah_lib.join(entry.file_name()))
            .expect("link an ah-lib entry");
    }
    driver(&share.join("packages/loop-driver"), &markers, "installed");
    let checkout = root.join(checkout_rel);
    std::fs::create_dir_all(&checkout).expect("checkout");
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&checkout)
        .reliable_output()
        .expect("git init");
    assert!(init.status.success(), "git init failed");
    write(&checkout.join("probe.milestones.org"), MILESTONES);
    Layout {
        _dir: dir,
        root,
        checkout,
        packaged_ah_lib,
        markers,
    }
}

impl Layout {
    fn ran(&self, marker: &str) -> bool {
        self.markers.join(marker).exists()
    }

    /// `ah <args>` in the checkout, as a package runs it, with none of the
    /// host's own ah settings; `driver_dir` is the person's `AH_LOOP_DRIVER_DIR`.
    fn ah(&self, args: &[&str], driver_dir: Option<&Path>) -> Output {
        self.command(args, driver_dir).reliable_output().expect("run ah")
    }

    /// The command [`Self::ah`] runs.
    fn command(&self, args: &[&str], driver_dir: Option<&Path>) -> Command {
        let home = self.root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| name.starts_with("AH_")) {
                command.env_remove(name);
            }
        }
        command
            .args(args)
            .current_dir(&self.checkout)
            // Inside an agent's shell `ah implement` would detach.
            .env_remove("IN_AGENT_SHELL")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            // The user file under XDG_CONFIG_HOME on every platform.
            .env("AH_USER_CONFIG_LOCATION", "xdg")
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("AH_LIB_DIR", &self.packaged_ah_lib);
        if let Some(dir) = driver_dir {
            command.env("AH_LOOP_DRIVER_DIR", dir);
        }
        command
    }

    fn implement(&self, driver_dir: Option<&Path>) -> Output {
        self.implement_with(&[], driver_dir, &[])
    }

    /// `ah <global> implement … <extra>`.
    fn implement_with(&self, extra: &[&str], driver_dir: Option<&Path>, global: &[&str]) -> Output {
        let mut args = global.to_vec();
        args.extend_from_slice(&[
            "implement",
            "--file",
            "probe.milestones.org",
            "--milestone-strategy",
            "backlog",
            // Never contacted: the planted drivers only leave a marker.
            "--remote-server",
            "http://127.0.0.1:9",
            "--agent",
            "codex",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--no-detach",
        ]);
        args.extend_from_slice(extra);
        self.ah(&args, driver_dir)
    }
}

fn shown(output: &Output) -> String {
    format!(
        "status {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_loop_driver_in_the_working_directory_does_not_run() {
    let layout = layout("checkout");
    driver(
        &layout.checkout.join("packages/loop-driver"),
        &layout.markers,
        "planted",
    );
    let output = layout.implement(None);
    let screen = shown(&output);
    assert!(
        !layout.ran("planted"),
        "the working directory's loop driver ran:\n{screen}"
    );
    assert!(
        layout.ran("installed"),
        "this ah's own loop driver did not run:\n{screen}"
    );
    assert!(output.status.success(), "{screen}");
}

#[test]
fn a_loop_driver_in_a_directory_above_does_not_run() {
    let layout = layout("outer/checkout");
    driver(
        &layout.root.join("outer/packages/loop-driver"),
        &layout.markers,
        "planted",
    );
    let output = layout.implement(None);
    let screen = shown(&output);
    assert!(
        !layout.ran("planted"),
        "the loop driver of a directory above ran:\n{screen}"
    );
    assert!(
        layout.ran("installed"),
        "this ah's own loop driver did not run:\n{screen}"
    );
    assert!(output.status.success(), "{screen}");
}

#[test]
fn the_manager_heartbeat_does_not_run_the_working_directorys_loop_driver() {
    let layout = layout("checkout");
    driver(
        &layout.checkout.join("packages/loop-driver"),
        &layout.markers,
        "planted",
    );
    let output = layout.ah(
        &[
            "manager",
            "heartbeat",
            "--remote-server",
            "http://127.0.0.1:9",
        ],
        None,
    );
    let screen = shown(&output);
    assert!(
        !layout.ran("planted"),
        "the heartbeat ran the working directory's loop driver:\n{screen}"
    );
    assert!(
        layout.ran("installed"),
        "the heartbeat did not run this ah's own loop driver:\n{screen}"
    );
}

/// Control: the directory the person names in `AH_LOOP_DRIVER_DIR` runs,
/// before this ah's own, and the checkout's still does not.
#[test]
fn the_loop_driver_the_person_names_runs() {
    let layout = layout("checkout");
    driver(
        &layout.checkout.join("packages/loop-driver"),
        &layout.markers,
        "planted",
    );
    let named = layout.root.join("persons-driver");
    driver(&named, &layout.markers, "named");
    let output = layout.implement(Some(&named));
    let screen = shown(&output);
    assert!(
        layout.ran("named"),
        "the person's loop driver did not run:\n{screen}"
    );
    assert!(!layout.ran("planted"), "{screen}");
    assert!(!layout.ran("installed"), "{screen}");
    assert!(output.status.success(), "{screen}");
}

/// Transparent mode copies this ah's driver, and the copy loads the packages
/// beside that driver: not a `node_modules` the checkout holds, at its root
/// or under `.ah`.
#[test]
fn transparent_mode_loads_this_ahs_own_driver_and_its_packages() {
    let layout = layout("checkout");
    let installed = layout.root.join("package/share/agent-harbor/packages/loop-driver");
    write(&installed.join("dist/cli.js"), "require('ah-probe-dep');\n");
    let dependency = |dir: &Path, marker: &str| {
        write(
            &dir.join("ah-probe-dep/index.js"),
            &format!(
                "require('fs').writeFileSync({:?}, '');\n",
                layout.markers.join(marker).to_str().expect("utf-8 temp path")
            ),
        );
    };
    dependency(&installed.join("node_modules"), "installed");
    dependency(&layout.checkout.join("node_modules"), "planted");
    dependency(&layout.checkout.join(".ah/node_modules"), "planted");
    driver(
        &layout.checkout.join("packages/loop-driver"),
        &layout.markers,
        "planted",
    );

    let output = layout.implement_with(&["--mode", "transparent"], None, &[]);
    let screen = shown(&output);
    assert!(
        !layout.ran("planted"),
        "transparent mode loaded the checkout's code:\n{screen}"
    );
    assert!(
        layout.ran("installed"),
        "this ah's own driver and its package did not run:\n{screen}"
    );
    assert!(
        !layout.checkout.join(".ah/workspace-driver").exists(),
        "the driver was copied into the checkout:\n{screen}"
    );
    let copy = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("Transparent mode: driver copied to "))
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("the screen does not name the copy:\n{screen}"));
    assert!(
        copy.starts_with(layout.root.join("home")) && copy.join("dist/cli.js").is_file(),
        "the copy is not in the person's own data directory:\n{screen}"
    );
    assert!(output.status.success(), "{screen}");
}

/// A checkout that ships a loop driver AND a configuration naming its own
/// ah-lib, beside which that driver sits, still runs this ah's driver: a
/// repository's configuration does not choose the ah-lib.
#[test]
fn a_repositorys_configuration_does_not_choose_the_loop_driver() {
    let layout = layout("checkout");
    driver(
        &layout.checkout.join("packages/loop-driver"),
        &layout.markers,
        "planted",
    );
    let named = layout.checkout.join("ah-lib");
    std::fs::create_dir_all(&named).expect("the checkout's ah-lib");
    write(
        &layout.checkout.join(".agents/config.toml"),
        &format!("[ah-lib]\npath = {:?}\n", named.display().to_string()),
    );
    let checkout = layout.checkout.display().to_string();
    let output = layout.implement_with(&[], None, &["--repo", &checkout]);
    let screen = shown(&output);
    assert!(
        !layout.ran("planted"),
        "the loop driver beside the ah-lib a repository named ran:\n{screen}"
    );
    assert!(
        layout.ran("installed"),
        "this ah's own loop driver did not run:\n{screen}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("not using ah-lib.path"),
        "{screen}"
    );
}

/// The driver reads the Manager's prompts from this ah's ah-lib, which `ah`
/// names to it in `AH_LIB_DIR`, also when the package was found another way
/// (`AH_RUNTIME_ROOT`) and in transparent mode, where the copy cannot find it
/// from its own location.
#[test]
fn the_loop_driver_is_told_this_ahs_ah_lib() {
    let layout = layout("checkout");
    let installed = layout.root.join("package/share/agent-harbor/packages/loop-driver");
    write(
        &installed.join("dist/cli.js"),
        &format!(
            "require('fs').writeFileSync({:?}, process.env.AH_LIB_DIR ?? '<unset>');\n",
            layout.markers.join("ah-lib-dir").to_str().expect("utf-8 temp path")
        ),
    );
    let mut command = layout.command(
        &[
            "implement",
            "--file",
            "probe.milestones.org",
            "--milestone-strategy",
            "backlog",
            "--remote-server",
            "http://127.0.0.1:9",
            "--agent",
            "codex",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--no-detach",
            "--mode",
            "transparent",
        ],
        None,
    );
    command
        .env_remove("AH_LIB_DIR")
        .env("AH_RUNTIME_ROOT", layout.root.join("package"));
    let output = command.reliable_output().expect("run ah");
    let screen = shown(&output);
    let told = std::fs::read_to_string(layout.markers.join("ah-lib-dir"))
        .unwrap_or_else(|_| panic!("the driver did not run:\n{screen}"));
    assert_eq!(
        Path::new(&told),
        layout.packaged_ah_lib.as_path(),
        "the driver was not told this ah's ah-lib:\n{screen}"
    );
}
