// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository recipe that names anything outside its checkout is refused
//! before any of it is read and before any runtime is reached
//! (`specs/Project-VM-Recipes.md` § "Secret + host-file hygiene").
//!
//! Mock justification: the VM runtime is `ah_vm_recipe::MockOrchestrator`.
//! The refusal tests assert that no runtime call happens at all, which the
//! mock records exactly; the stage-swap tests need a program that runs in an
//! earlier stage and changes the host at a known moment, which the mock's
//! exec hook provides and a real VM cannot make deterministic. The `ah`
//! binary test runs the real CLI with stub runtimes on `PATH`. The real
//! container runtime is exercised by
//! `crates/ah-vm-recipe/tests/outside_refusal_podman_live.rs`.
//!
//! "Never read" is proved with a FIFO: a build that opens it blocks in
//! `open(2)` until a writer appears, so the worker thread misses its deadline
//! and the test fails (after opening the writer end to release it).
#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use ah_cli::vm::recipe::{VmBuildArgs, VmStartingPointArgs, run_vm_build, run_vm_starting_point};
use ah_process_output::ReliableOutput;
use ah_vm_recipe::MockOrchestrator;

const REFUSAL: &str = "would read from outside its checkout";
const MARKER: &[u8] = b"outside-marker-7f3a";

/// Writes one recipe text for a layout.
type RecipeForm = Box<dyn Fn(&Layout) -> String>;

struct Layout {
    _tmp: tempfile::TempDir,
    checkout: PathBuf,
    outside: PathBuf,
    recipe: PathBuf,
}

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let checkout = base.join("checkout");
    let outside = base.join("outside");
    // `.hg` marks the checkout, so it is this folder wherever the
    // temporary directory lies; `a_recipe_outside_any_checkout_*` drops it.
    for dir in [".hg", ".ah", "stages", "helpers/sub", "work"] {
        std::fs::create_dir_all(checkout.join(dir)).unwrap();
    }
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(checkout.join("stages/a.sh"), "#!/bin/sh\necho a\n").unwrap();
    std::fs::write(checkout.join("stages/b.sh"), "#!/bin/sh\necho b\n").unwrap();
    std::fs::write(checkout.join("helpers/tool.sh"), "inside\n").unwrap();
    std::fs::write(checkout.join("helpers/sub/tool.sh"), "inside\n").unwrap();
    std::fs::write(outside.join("secret"), MARKER).unwrap();
    std::fs::write(outside.join("tool.sh"), MARKER).unwrap();
    let fifo =
        std::ffi::CString::new(outside.join("pipe").into_os_string().into_encoded_bytes()).unwrap();
    // SAFETY: `fifo` is a valid NUL-terminated path for the call's duration.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
    let recipe = checkout.join(".ah/vm-recipe.toml");
    Layout {
        _tmp: tmp,
        checkout,
        outside,
        recipe,
    }
}

/// A family that never crosses the host OS, so writable shares stay valid.
fn family() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos-tahoe"
    } else {
        "linux-nixos-24.11"
    }
}

/// Two stages; `alpha` and `beta` are appended to each stage's table.
fn write_recipe(l: &Layout, alpha: &str, beta: &str) {
    let body = format!(
        r#"
[recipe]
name = "gate"
description = "outside-reference gate"
output_image_pattern = "ah-{{family}}-{{project}}"

[base]
image = "ah-test-base"
family = "{family}"

[[stage]]
name = "alpha"
script = "stages/a.sh"
user = "admin"
{alpha}

[[stage]]
name = "beta"
script = "stages/b.sh"
user = "admin"
{beta}

[output]
tags = ["latest"]
"#,
        family = family()
    );
    std::fs::write(&l.recipe, body).unwrap();
}

/// A TOML basic string; every character outside printable ASCII is escaped.
fn toml_str(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            _ => out.push_str(&format!("\\U{:08X}", c as u32)),
        }
    }
    out.push('"');
    out
}

fn host_file(source: &str) -> String {
    format!(
        "[[stage.host_file]]\nsource = {}\ndest = \"/tmp/hf\"\noptional = true\n",
        toml_str(source)
    )
}

/// Points the build's caches and `~` at this test's folders.
fn isolate(l: &Layout) {
    std::env::set_var("XDG_CACHE_HOME", l.checkout.parent().unwrap().join("cache"));
    std::env::set_var("HOME", &l.outside);
    std::env::remove_var("AH_GATE_TEST_DIR");
    std::env::remove_var("AH_GATE_TEST_UNSET");
    std::env::remove_var("AH_GATE_TEST_TOKEN");
}

fn on_worker<T: Send + 'static>(l: &Layout, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(result) => result,
        Err(_) => {
            let _writer = std::fs::OpenOptions::new().write(true).open(l.outside.join("pipe"));
            panic!("the build blocked, most likely opening the outside FIFO");
        }
    }
}

fn build(l: &Layout, mock: Arc<MockOrchestrator>) -> Result<String, String> {
    let args = VmBuildArgs {
        recipe: Some(l.recipe.clone()),
        backend: None,
        tag: None,
        cache_from: None,
        from_stage: None,
        no_cache: true,
        rebuild: false,
        keep_on_failure: false,
        auto: true,
    };
    let root = l.checkout.clone();
    on_worker(l, move || {
        run_vm_build(mock, &args, Some(&root), false).map_err(|e| format!("{e:#}"))
    })
}

fn starting_point(l: &Layout, mock: Arc<MockOrchestrator>) -> Result<String, String> {
    let args = VmStartingPointArgs {
        from_recipe: Some(l.recipe.clone()),
        clean: false,
        dirty: false,
        r#ref: None,
        backend: None,
        rebuild: false,
        dry_run: false,
    };
    let root = l.checkout.clone();
    on_worker(l, move || {
        run_vm_starting_point(mock, &args, Some(&root), true).map_err(|e| format!("{e:#}"))
    })
}

fn assert_refused(what: &str, result: &Result<String, String>, mock: &MockOrchestrator) {
    let error = result.as_ref().expect_err(&format!("{what}: must be refused"));
    assert!(error.contains(REFUSAL), "{what}: wrong refusal: {error}");
    assert!(
        mock.calls().is_empty(),
        "{what}: the runtime was reached: {:?}",
        mock.calls()
    );
}

// Falsifying mutation: delete the gate call in `run_vm_build`. The `~`,
// absolute, `..` and variable forms then block on the FIFO (the cache key
// reads it) or fail with a resolver error, and the link forms are followed.
#[test]
#[serial_test::serial(env)]
fn every_outside_form_is_refused_before_a_runtime_call_or_a_read() {
    let _env = env_snapshot::EnvSnapshot::take();
    let secret_file = |p: &str| {
        format!(
            "[[stage.secret]]\nhost_file = {}\nexpose_as = \"S\"\noptional = true\n",
            toml_str(p)
        )
    };
    let forms: Vec<(&str, RecipeForm)> = vec![
        ("tilde", Box::new(|_: &Layout| host_file("~/pipe"))),
        (
            "absolute",
            Box::new(|l: &Layout| host_file(&l.outside.join("pipe").display().to_string())),
        ),
        (
            "dot-dot",
            Box::new(|_: &Layout| host_file("../outside/pipe")),
        ),
        (
            "variable",
            Box::new(|l: &Layout| {
                std::env::set_var("AH_GATE_TEST_DIR", &l.outside);
                host_file("${AH_GATE_TEST_DIR}/pipe")
            }),
        ),
        (
            // An unset variable reads as nothing: `${UNSET}/abs/path` names
            // `/abs/path`, refused because it exists.
            "unset-variable-then-absolute",
            Box::new(|l: &Layout| {
                host_file(&format!(
                    "${{AH_GATE_TEST_UNSET}}{}",
                    l.outside.join("pipe").display()
                ))
            }),
        ),
        (
            // By its text `work/x/l` stays inside; through `a` it is the
            // checkout's parent.
            "link-through-another-link-in-a-share",
            Box::new(|l: &Layout| {
                let x = l.checkout.join("work/x");
                std::fs::create_dir_all(&x).unwrap();
                std::os::unix::fs::symlink("../..", x.join("a")).unwrap();
                std::os::unix::fs::symlink("a/..", x.join("l")).unwrap();
                "[[stage.share]]\nhost = \"work\"\ntag = \"work\"\nmode = \"ro\"\n".to_string()
            }),
        ),
        (
            // A link that stays inside is refused too: the copy follows none.
            "host-file-through-an-inside-link",
            Box::new(|l: &Layout| {
                std::os::unix::fs::symlink("tool.sh", l.checkout.join("helpers/ln2")).unwrap();
                host_file("helpers/ln2")
            }),
        ),
        (
            // The glob cuts a name: the folder before it holds the link.
            "cache-input-glob-over-a-link",
            Box::new(|l: &Layout| {
                std::os::unix::fs::symlink(l.outside.join("pipe"), l.checkout.join("work/creds"))
                    .unwrap();
                "cache_key_inputs = [\"work/cre*\"]\n".to_string()
            }),
        ),
        (
            "variable-fallback",
            Box::new(|_: &Layout| host_file("${AH_GATE_TEST_UNSET:-../outside}/pipe")),
        ),
        (
            "link-to-outside-file",
            Box::new(|l: &Layout| {
                std::os::unix::fs::symlink(l.outside.join("pipe"), l.checkout.join("helpers/ln"))
                    .unwrap();
                host_file("helpers/ln")
            }),
        ),
        (
            "link-to-outside-folder",
            Box::new(|l: &Layout| {
                std::os::unix::fs::symlink(&l.outside, l.checkout.join("helpers/out")).unwrap();
                host_file("helpers/out/pipe")
            }),
        ),
        (
            "secret-file-tilde",
            Box::new(move |_: &Layout| secret_file("~/pipe")),
        ),
        (
            "stage-script-link",
            Box::new(|l: &Layout| {
                std::fs::remove_file(l.checkout.join("stages/a.sh")).unwrap();
                std::os::unix::fs::symlink(l.outside.join("pipe"), l.checkout.join("stages/a.sh"))
                    .unwrap();
                String::new()
            }),
        ),
    ];
    for (name, extra) in forms {
        for path in ["build", "starting-point"] {
            let l = layout();
            isolate(&l);
            write_recipe(&l, &extra(&l), "");
            let mock = Arc::new(MockOrchestrator::new());
            let result = if path == "build" {
                build(&l, mock.clone())
            } else {
                starting_point(&l, mock.clone())
            };
            assert_refused(&format!("{name} via {path}"), &result, &mock);
        }
    }
}

fn git(checkout: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(checkout)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .status()
        .expect("git is needed by this test");
    assert!(status.success(), "git {args:?}");
}

// A tracked link that points outside stops a recipe only when something the
// build takes in holds it, and the refusal names it. Falsifying mutations:
// drop the link scan from the gate (the second build is not refused), or
// scan the whole repository (the first one is).
#[test]
#[serial_test::serial(env)]
fn a_tracked_outside_link_is_refused_only_inside_a_build_input() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    std::fs::create_dir_all(l.checkout.join("docs")).unwrap();
    std::os::unix::fs::symlink("../../outside/secret", l.checkout.join("docs/away")).unwrap();
    std::fs::write(l.checkout.join("work/readme"), "inside\n").unwrap();
    git(&l.checkout, &["init", "-q"]);
    git(&l.checkout, &["add", "docs/away", "work/readme"]);
    let share = "[[stage.share]]\nhost = \"work\"\ntag = \"work\"\nmode = \"ro\"\n";
    write_recipe(&l, share, "");
    let mock = Arc::new(MockOrchestrator::new());
    build(&l, mock).expect("a link outside every build input does not stop the recipe");

    std::os::unix::fs::symlink("../../outside/secret", l.checkout.join("work/creds")).unwrap();
    git(&l.checkout, &["add", "work/creds"]);
    let mock = Arc::new(MockOrchestrator::new());
    let result = build(&l, mock.clone());
    assert_refused("tracked link in a share", &result, &mock);
    let error = result.unwrap_err();
    assert!(error.contains("work/creds"), "the link is named: {error}");
    assert!(
        !error.contains("docs/away"),
        "only links in build inputs: {error}"
    );
}

// Without a checkout the recipe root is the root. Falsifying mutation: let
// `checkout_root` fall back to `/` (or the filesystem root of the recipe).
#[test]
#[serial_test::serial(env)]
fn a_recipe_outside_any_checkout_is_bounded_by_its_recipe_root() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    std::fs::remove_dir(l.checkout.join(".hg")).unwrap();
    let marked = l
        .checkout
        .ancestors()
        .find(|dir| [".git", ".hg", ".jj"].iter().any(|vcs| dir.join(vcs).exists()));
    assert!(
        marked.is_none(),
        "not run here: the temporary folder lies in {marked:?}"
    );
    write_recipe(&l, &host_file("../outside/secret"), "");
    let mock = Arc::new(MockOrchestrator::new());
    assert_refused("no checkout", &build(&l, mock.clone()), &mock);
}

// A home folder kept as a checkout does not make all of it inside: the
// recipe root bounds a recipe found below it. Falsifying mutation: drop the
// home check in `checkout_root`.
#[test]
#[serial_test::serial(env)]
fn a_home_folder_checkout_does_not_widen_the_root() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    std::fs::remove_dir(l.checkout.join(".hg")).unwrap();
    let home = l.checkout.parent().unwrap();
    std::fs::create_dir_all(home.join(".git")).unwrap();
    std::env::set_var("HOME", home);
    write_recipe(&l, &host_file("../outside/secret"), "");
    let mock = Arc::new(MockOrchestrator::new());
    assert_refused("home checkout", &build(&l, mock.clone()), &mock);
}

// The schema rejects a cache glob that climbs with `..`, before the gate.
// Falsifying mutation: drop that check from the schema.
#[test]
fn a_cache_glob_that_climbs_is_rejected_when_parsed() {
    let l = layout();
    write_recipe(
        &l,
        "cache_key_inputs = [\"stages/*/../../outside/**\"]\n",
        "",
    );
    let text = std::fs::read_to_string(&l.recipe).unwrap();
    assert!(ah_vm_recipe::Recipe::from_str(&text).is_err());
}

// An inside path reached through a linked prefix (here the home folder) is
// inside. Falsifying mutation: drop `onto_checkout`; it is then refused.
#[test]
#[serial_test::serial(env)]
fn an_inside_path_through_a_linked_home_builds() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    let alias = l.checkout.parent().unwrap().join("alias");
    std::os::unix::fs::symlink(&l.checkout, &alias).unwrap();
    std::env::set_var("HOME", &alias);
    write_recipe(&l, &host_file("~/helpers/tool.sh"), "");
    let mock = Arc::new(MockOrchestrator::new());
    build(&l, mock.clone()).expect("an inside path builds");
    let copied = mock.copied_host_file_bytes();
    assert!(
        copied
            .iter()
            .any(|(dest, bytes)| dest == "/tmp/hf" && bytes.as_deref() == Some(&b"inside\n"[..])),
        "{copied:?}"
    );
}

// Falsifying mutation: make the gate skip `host_env` secrets.
#[test]
#[serial_test::serial(env)]
fn a_set_host_env_is_refused_without_its_value_and_an_unset_one_builds() {
    let _env = env_snapshot::EnvSnapshot::take();
    let secret =
        "[[stage.secret]]\nhost_env = \"AH_GATE_TEST_TOKEN\"\nexpose_as = \"T\"\noptional = true\n";
    let l = layout();
    isolate(&l);
    write_recipe(&l, secret, "");
    std::env::set_var("AH_GATE_TEST_TOKEN", "tok-value-9c1e");
    let mock = Arc::new(MockOrchestrator::new());
    let result = build(&l, mock.clone());
    assert_refused("set host_env", &result, &mock);
    let error = result.unwrap_err();
    assert!(error.contains("AH_GATE_TEST_TOKEN"), "{error}");
    assert!(
        !error.contains("tok-value-9c1e"),
        "the value must not be shown: {error}"
    );

    std::env::remove_var("AH_GATE_TEST_TOKEN");
    let mock = Arc::new(MockOrchestrator::new());
    build(&l, mock).expect("an unset optional host_env reads nothing and builds");
}

// Negative control and anti-vacuity guard for the tests above: the same
// harness, with only inside references, builds and copies the inside bytes.
// Falsifying mutation: make the gate refuse every host_file; this fails.
#[test]
#[serial_test::serial(env)]
fn negative_control_inside_references_build_and_copy_inside_bytes() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    write_recipe(
        &l,
        &host_file("helpers/tool.sh"),
        &host_file("./helpers/sub/../tool.sh"),
    );
    let mock = Arc::new(MockOrchestrator::new());
    let out = build(&l, mock.clone()).expect("inside references build");
    assert!(out.contains("built image:"), "{out}");
    let copied = mock.copied_host_file_bytes();
    let inside: Vec<_> = copied.iter().filter(|(dest, _)| dest == "/tmp/hf").collect();
    assert_eq!(inside.len(), 2, "both host files are copied: {copied:?}");
    for (_, bytes) in inside {
        assert_eq!(bytes.as_deref(), Some(&b"inside\n"[..]));
    }
}

// Falsifying mutation: classify an unset `${VAR}` as an outside reference.
#[test]
#[serial_test::serial(env)]
fn an_optional_reference_that_resolves_to_nothing_builds() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    write_recipe(&l, &host_file("${AH_GATE_TEST_UNSET}/ah"), "");
    let mock = Arc::new(MockOrchestrator::new());
    build(&l, mock.clone()).expect("a reference to nothing reads nothing");
    assert!(
        mock.copied_host_file_bytes().iter().all(|(dest, _)| dest != "/tmp/hf"),
        "nothing is copied for it"
    );
}

// Falsifying mutation: print the reference with `{}` instead of escaping it,
// or cut it to a fixed length.
#[test]
#[serial_test::serial(env)]
fn the_refusal_escapes_repository_text_and_never_shortens_it() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    let long = "a".repeat(600);
    let source = format!("{}/\u{1b}[2J\u{202e}x\n{long}", l.outside.display());
    write_recipe(&l, &host_file(&source), "");
    let mock = Arc::new(MockOrchestrator::new());
    let result = build(&l, mock.clone());
    assert_refused("escaped", &result, &mock);
    let error = result.unwrap_err();
    for raw in ['\u{1b}', '\u{202e}', '\n'] {
        assert!(!error.contains(raw), "raw {raw:?} in: {error:?}");
    }
    for shown in ["\\u{1b}[2J", "\\u{202e}x", "\\u{a}", long.as_str()] {
        assert!(error.contains(shown), "{shown:?} missing in: {error:?}");
    }
}

// Falsifying mutation: make the gate skip recipes that have a writable share.
#[test]
#[serial_test::serial(env)]
fn a_vm_recipe_with_a_writable_share_and_an_outside_path_is_refused() {
    let _env = env_snapshot::EnvSnapshot::take();
    let l = layout();
    isolate(&l);
    let share = "[[stage.share]]\nhost = \"work\"\ntag = \"work\"\nmode = \"rw\"\n";
    write_recipe(&l, share, &host_file("../outside/secret"));
    let mock = Arc::new(MockOrchestrator::new());
    assert_refused("writable share", &build(&l, mock.clone()), &mock);
}

/// A writable-share recipe with only inside references, whose first stage
/// runs a program that swaps the second stage's host file (or its parent
/// folder) for a link to an outside file. The outside bytes must never reach
/// the VM; refusing the copy is fine.
fn swapped_by_an_earlier_stage(parent: bool) {
    let l = layout();
    isolate(&l);
    let share = "[[stage.share]]\nhost = \"work\"\ntag = \"work\"\nmode = \"rw\"\n";
    let source = if parent {
        "helpers/sub/tool.sh"
    } else {
        "helpers/tool.sh"
    };
    write_recipe(&l, share, &host_file(source));
    let mock = Arc::new(MockOrchestrator::new());
    let swapped = Arc::new(AtomicBool::new(false));
    let (checkout, outside, flag) = (l.checkout.clone(), l.outside.clone(), swapped.clone());
    mock.set_exec_hook(Box::new(move |cmd: &[&str]| {
        let alpha_runs = cmd.first().is_some_and(|c| c.contains("ah-vm-build-alpha/"));
        if !alpha_runs || cmd[0].ends_with("chmod") || flag.swap(true, Ordering::SeqCst) {
            return;
        }
        if parent {
            std::fs::rename(
                checkout.join("helpers/sub"),
                checkout.join("helpers/sub.orig"),
            )
            .unwrap();
            std::os::unix::fs::symlink(&outside, checkout.join("helpers/sub")).unwrap();
        } else {
            std::fs::remove_file(checkout.join("helpers/tool.sh")).unwrap();
            std::os::unix::fs::symlink(outside.join("secret"), checkout.join("helpers/tool.sh"))
                .unwrap();
        }
    }));
    let result = build(&l, mock.clone());
    let error = result.expect_err("the swapped copy is refused");
    assert!(error.contains("is a link"), "refused for the link: {error}");
    assert!(
        swapped.load(Ordering::SeqCst),
        "the first stage's program ran"
    );
    for (dest, bytes) in mock.copied_host_file_bytes() {
        let leaked = bytes.is_some_and(|b| b.windows(MARKER.len()).any(|w| w == MARKER));
        assert!(!leaked, "outside bytes reached {dest}");
    }
}

// Falsifying mutation: hand `copy_to_vm` the live path instead of the copy
// taken through the descriptor opened at the check.
#[test]
#[serial_test::serial(env)]
fn a_file_swapped_by_an_earlier_stage_never_delivers_outside_bytes() {
    let _env = env_snapshot::EnvSnapshot::take();
    swapped_by_an_earlier_stage(false);
}

// Falsifying mutation: open the parent folders following links.
#[test]
#[serial_test::serial(env)]
fn a_parent_folder_swapped_by_an_earlier_stage_never_delivers_outside_bytes() {
    let _env = env_snapshot::EnvSnapshot::take();
    swapped_by_an_earlier_stage(true);
}

// An optional host file that is not there is left out, and the CLI says so.
// Falsifying mutation: drop the note in `refuse_outside_recipe_references`.
#[test]
#[serial_test::serial(env)]
fn the_cli_says_when_an_optional_host_file_is_absent() {
    let l = layout();
    write_recipe(&l, &host_file("target/debug/ah"), "");
    let log = l.outside.join("runtime.log");
    let out = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["vm", "build", "--recipe"])
        .arg(&l.recipe)
        .current_dir(&l.checkout)
        .env("PATH", stub_path(&l.outside.join("bin"), &log))
        .env("HOME", &l.outside)
        .env("XDG_CACHE_HOME", l.outside.join("cache"))
        .env("XDG_CONFIG_HOME", l.outside.join("config"))
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains(REFUSAL), "{stderr}");
    assert!(
        stderr.contains("optional host_file target/debug/ah of stage alpha was not found"),
        "{stderr}"
    );
}

/// Stub runtimes that log their own name: the refusal must reach none.
fn stub_path(dir: &Path, log: &Path) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).unwrap();
    for name in [
        "docker",
        "podman",
        "nerdctl",
        "tart",
        "limactl",
        "qemu-system-x86_64",
        "qemu-system-aarch64",
        "qemu-img",
        "virsh",
        "prlctl",
    ] {
        let stub = dir.join(name);
        std::fs::write(
            &stub,
            format!("#!/bin/sh\necho {name} >> '{}'\nexit 1\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut path = dir.as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    path
}

// Paths A (`vm build`), E (`vm rebuild`) and D (`vm starting-point --json`,
// which branch maintenance spawns): exit 3 and `approval_required`, before
// any runtime is probed. Falsifying mutation: map the refusal to exit 1, or
// move the gate after backend selection.
#[test]
#[serial_test::serial(env)]
fn the_cli_exits_3_with_approval_required_before_probing_a_runtime() {
    let l = layout();
    write_recipe(&l, &host_file("../outside/secret"), "");
    let log = l.outside.join("runtime.log");
    let path = stub_path(&l.outside.join("bin"), &log);
    let recipe = l.recipe.display().to_string();
    let r = recipe.as_str();
    for args in [
        vec!["vm", "build", "--recipe", r],
        vec!["vm", "rebuild", r],
        vec!["vm", "starting-point", "--from-recipe", r, "--json"],
        vec!["vm", "starting-point", "--from-recipe", r, "--dry-run"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(&args)
            .current_dir(&l.checkout)
            .env("PATH", &path)
            .env("HOME", &l.outside)
            .env("XDG_CACHE_HOME", l.outside.join("cache"))
            .env("XDG_CONFIG_HOME", l.outside.join("config"))
            .stdin(Stdio::null())
            .reliable_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {stderr}");
        assert!(stderr.contains("approval_required"), "{args:?}: {stderr}");
        assert!(stderr.contains(REFUSAL), "{args:?}: {stderr}");
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(calls.is_empty(), "{args:?}: runtimes probed: {calls}");
    }
}
