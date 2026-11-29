// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures of the NSP8 tests: real Git repositories that are real Reprobuild
//! projects, laid out as a materialized workspace, and the `repro` they are
//! built with.
//!
//! A project here is a small C library built by a build file (`repro.nim`)
//! with the compiler Reprobuild provisions into its store root (`zig`), as
//! Reprobuild's own cross-checkout fixtures are (a compile and an archive
//! action under the `hybrid` input-check policy). Its source carries a marker
//! string unique to the repository, which the conformance suite looks for in
//! what an artifact transports; its build file reads the configuration Agent
//! Harbor passes (`ah-configuration.json`) and turns the `defines` it lists
//! into compile definitions, so a configuration that differs in `defines`
//! changes the library the project builds.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::conformance::{ConformanceFixture, FixtureRepository};
use ah_cache_algebra::digest::copy_tree;
use ah_process_output::ReliableOutput as _;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The first Reprobuild with `repro cache key`, `explain` and `sharing`.
pub const MINIMUM_REPRO: (u64, u64, u64) = (0, 2, 29);

/// The `repro` the tests run: `AH_TEST_REPRO` (an absolute path) when set,
/// else `repro` on `PATH`. One older than the commands the backend runs
/// fails the test; nothing is skipped.
pub fn repro_program() -> String {
    let program = std::env::var("AH_TEST_REPRO").unwrap_or_else(|_| "repro".to_string());
    let output = Command::new(&program)
        .arg("--version")
        .reliable_output()
        .unwrap_or_else(|e| panic!("cannot run {program}: {e}; set AH_TEST_REPRO to a repro built from Reprobuild's agents revision"));
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let version = printed.split_whitespace().last().unwrap_or_default().to_string();
    let mut parts = version.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0));
    let found = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    assert!(
        found >= MINIMUM_REPRO,
        "{program} is repro {version}; the Reprobuild cache backend needs 0.2.29 or newer (`repro cache key`, `explain`, `sharing`): move the Reprobuild pin (metacraft-github-actions pins/reprobuild.json) or set AH_TEST_REPRO"
    );
    program
}

/// The directory `repro` realizes tools into, shared by every test of a
/// run: realizing the toolchain is a large download, and the store is
/// content addressed. `REPRO_CONFORMANCE_STORE` names one that survives
/// between runs.
pub fn shared_repro_store() -> PathBuf {
    let dir = match std::env::var_os("REPRO_CONFORMANCE_STORE") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("nsp8-repro-store"),
    };
    std::fs::create_dir_all(&dir).expect("repro store root");
    std::path::absolute(dir).expect("absolute store root")
}

/// A per-test log under the target directory, named on failure only.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("nsp8");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = writeln!(std::io::stderr(), "test log: {}", self.path.display());
        }
    }
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.current_dir(dir).args(args);
    for variable in ah_reprobuild_materializer::repro::REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    let output = command.reliable_output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The build file of project `id`. `path_dependent` makes the project embed
/// its checkout path in a generated input of its compile (a header the build
/// file writes when the graph is evaluated), so that what keys the compile
/// depends on where the project is.
fn build_file(id: &str, path_dependent: bool) -> String {
    let (generated, include, inputs) = if path_dependent {
        (
            "    createDir(root / \"gen\")\n    \
             writeFile(root / \"gen/checkout.h\", \"#define CHECKOUT \\\"\" & root & \"\\\"\\n\")\n",
            "\"-I\", root / \"gen\", ",
            ", root / \"gen/checkout.h\"",
        )
    } else {
        ("", "", "")
    };
    format!(
        r#"import std/[os, json]
import repro_project_dsl

package nsp8_{id}:
  defaultToolProvisioning "tarball"
  uses:
    "zig >=0.14 <0.15"
  build:
    let root = activeProviderProjectRoot()
    # The configuration Agent Harbor passes, as `defines`.
    let configuration = root / "ah-configuration.json"
    var defines: seq[string] = @[]
    if fileExists(configuration):
      providerFileInput(configuration)
      for define in parseJson(readFile(configuration)){{"defines"}}.getElems():
        defines.add("-D" & define.getStr())
{generated}    let zigEnv = @[("ZIG_GLOBAL_CACHE_DIR", root / ".repro/zig-cache"),
      ("ZIG_LOCAL_CACHE_DIR", root / ".repro/zig-cache/local")]
    let cc: seq[string] = @["zig", "cc"]
    let ar: seq[string] = @["zig", "ar"]
    let obj = root / "out/lib{id}.o"
    let archive = root / "out/lib{id}.a"
    createDir(root / "out")
    let compile = buildAction(id = "{id}-compile",
      call = inlineExecCall(cc & @["-c", "-O2", "-g0"] & defines &
        @[{include}"-o", obj, root / "src/lib.c"], root),
      inputs = @[root / "src/lib.c"{inputs}], outputs = @[obj], pool = "compile",
      dependencyPolicy = automaticMonitorPolicy(),
      actionCachePolicy = acfpHybrid,
      env = zigEnv,
      toolIdentityRefs = @["zig"])
    let archiveAction = buildAction(id = "{id}-archive",
      call = inlineExecCall(ar & @["rcs", archive, obj], root),
      deps = @[compile.id], inputs = @[obj], outputs = @[archive],
      pool = "compile", dependencyPolicy = automaticMonitorPolicy(),
      actionCachePolicy = acfpHybrid,
      env = zigEnv,
      toolIdentityRefs = @["zig"])
    defaultBuildAction(archiveAction)
"#
    )
}

/// The library source: the repository's marker, an `add` function and, when
/// the `EXTRA` definition is given, a `mul` function.
fn library_source(id: &str, marker: &str, path_dependent: bool) -> String {
    let checkout = if path_dependent {
        "#include \"checkout.h\"\nconst char ah_checkout[] = CHECKOUT;\n"
    } else {
        ""
    };
    format!(
        "{checkout}const char ah_marker[] = \"{marker}\";\n\
         int {id}_add(int a, int b) {{ return a + b; }}\n\
         #ifdef EXTRA\nint {id}_mul(int a, int b) {{ return a * b; }}\n#endif\n"
    )
}

/// Write one project at `dir` and commit it; returns its HEAD and a second
/// commit (another real revision of the repository).
fn write_project(dir: &Path, id: &str, marker: &str, path_dependent: bool) -> (String, String) {
    std::fs::create_dir_all(dir.join("src")).expect("src");
    std::fs::write(
        dir.join("src/lib.c"),
        library_source(id, marker, path_dependent),
    )
    .expect("lib.c");
    std::fs::write(dir.join("repro.nim"), build_file(id, path_dependent)).expect("repro.nim");
    std::fs::write(
        dir.join(".gitignore"),
        ".repro/\nout/\ngen/\nah-configuration.json\n",
    )
    .expect("gitignore");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "-A"]);
    let commit = |message: &str| {
        git(
            dir,
            &[
                "-c",
                "user.email=nsp8@example.invalid",
                "-c",
                "user.name=nsp8",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                message,
            ],
        );
        git(dir, &["rev-parse", "HEAD"])
    };
    let first = commit("first");
    let second = commit("second");
    // The layout is at the first revision.
    git(dir, &["reset", "-q", "--hard", &first]);
    (first, second)
}

/// The three repositories of a suite fixture and the layouts holding them.
pub struct SuiteFixture {
    pub fixture: ConformanceFixture,
    /// Each repository's project directory in `workspace_root`.
    pub projects: BTreeMap<String, PathBuf>,
}

/// Build a conformance fixture under `parent`: repositories `alpha`, `beta`
/// and `gamma`, each a Reprobuild project with a marker of its own, in a
/// layout at `parent/workspace` and a copy of it at
/// `parent/relocated/deeper/ws`. `path_dependent` lists the repositories
/// whose keys name their checkout.
pub fn suite_fixture(parent: &Path, path_dependent: &[&str]) -> SuiteFixture {
    let nonce = format!(
        "{:x}{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    );
    let workspace_root = parent.join("workspace");
    let relocated_root = parent.join("relocated").join("deeper").join("ws");
    let mut repositories = BTreeMap::new();
    let mut projects = BTreeMap::new();
    for id in ["alpha", "beta", "gamma"] {
        let marker = format!("AH-NSP8-MARKER-{id}-{nonce}");
        let dir = workspace_root.join(id);
        std::fs::create_dir_all(&dir).expect("repository directory");
        let (revision, alternate_revision) =
            write_project(&dir, id, &marker, path_dependent.contains(&id));
        copy_tree(&dir, &relocated_root.join(id), &[]).expect("relocated copy");
        projects.insert(id.to_string(), dir);
        repositories.insert(
            id.to_string(),
            FixtureRepository {
                path: id.to_string(),
                revision,
                alternate_revision,
                marker,
            },
        );
    }
    let configuration = |defines: &[&str]| -> Map<String, Value> {
        serde_json::from_value(json!({ "profile": "release", "defines": defines }))
            .expect("configuration")
    };
    SuiteFixture {
        fixture: ConformanceFixture {
            workspace_root: std::path::absolute(&workspace_root).expect("absolute"),
            relocated_root: std::path::absolute(&relocated_root).expect("absolute"),
            repositories,
            configuration: configuration(&["BASE"]),
            alternate_configuration: configuration(&["BASE", "EXTRA"]),
            toolchain: BTreeMap::from([("zig".to_string(), "0.14.1".to_string())]),
            alternate_toolchain: BTreeMap::from([("zig".to_string(), "0.14.2".to_string())]),
            tenant: "org-nsp8-a".to_string(),
            alternate_tenant: "org-nsp8-b".to_string(),
            // The projects' outputs are their declared build outputs, not a
            // copy of their directories, so no path subset is declared: a
            // cut to `paths` is checked by identity. Not a Reprobuild
            // workspace (no `repos/`), so not deliverable.
            path_subset: None,
            deliverable: false,
        },
        projects,
    }
}

/// A Cargo project built by the typed `cargo` tool, one action for the whole
/// invocation, as Reprobuild's own cross-checkout fixture builds it
/// (`--tool-provisioning=path`, offline, locked). Reprobuild declares such a
/// project not shareable across checkouts; it is only planned here.
pub fn write_cargo_project(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).expect("src");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"nsp8-cargo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("Cargo.toml");
    std::fs::write(
        dir.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"nsp8-cargo\"\nversion = \"0.1.0\"\n",
    )
    .expect("Cargo.lock");
    std::fs::write(
        dir.join("src/main.rs"),
        "fn main() { println!(\"nsp8\"); }\n",
    )
    .expect("main.rs");
    std::fs::write(
        dir.join("repro.nim"),
        r#"import repro_project_dsl

package nsp8_cargo:
  defaultToolProvisioning "path"

  uses:
    "cargo"
    "rustc"
    "gcc"

  build:
    let sources = @["Cargo.toml", "Cargo.lock", "src/main.rs"]
    let workspace = cargo.build(actionId = "workspace", locked = true,
      offline = true, targetDir = "target/workspace", extraInputs = sources,
      extraOutputs = @["target/workspace/debug/nsp8-cargo"])
    discard collect("default", @[workspace])
"#,
    )
    .expect("repro.nim");
    std::fs::write(dir.join(".gitignore"), ".repro/\ntarget/\n").expect("gitignore");
    git(dir, &["init", "-q"]);
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.email=nsp8@example.invalid",
            "-c",
            "user.name=nsp8",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "cargo project",
        ],
    );
}
