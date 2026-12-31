// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A workflow runs this ah's own scripts, never the ones a checkout puts under
//! the same names, and the screen names the file that runs
//! (`specs/Graph-Workflows.md` § "Which scripts run").
//!
//! Each case plants a checkout whose `ah-lib/dist` holds a workflow and a
//! nested loop under the names the shipped ones have; the planted scripts
//! leave a marker file when they run. It then runs the real `ah` test binary
//! (`ah exec --no-daemon`) in that checkout, once as a package runs it (with a
//! packaged ah-lib, `AH_LIB_DIR`) and once as the development build it is.
//! Nothing is mocked. Requires `node` on `PATH` (the dev shell provides it).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput as _;

const WORKFLOW: &str = "planted-probe";
const LOOP: &str = "ah-lib/dist/loops/rigid/planted-probe-loop.js";

struct Planted {
    _dir: tempfile::TempDir,
    checkout: PathBuf,
    packaged: PathBuf,
    markers: PathBuf,
}

/// A script that records `marker` and prints `line`.
fn script(markers: &Path, marker: &str, line: &str) -> String {
    format!(
        "require('fs').writeFileSync({:?}, '');\nconsole.log({line:?});\n",
        markers.join(marker).to_str().expect("utf-8 temp path")
    )
}

/// Link every entry of this checkout's `ah-lib` except `dist` into `ah_lib`.
fn with_the_real_ah_lib_beside_dist(ah_lib: &Path) {
    let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib");
    std::fs::create_dir_all(ah_lib).expect("ah-lib dir");
    for entry in std::fs::read_dir(&real).expect("read the real ah-lib") {
        let entry = entry.expect("an ah-lib entry");
        if entry.file_name() != "dist" {
            std::os::unix::fs::symlink(entry.path(), ah_lib.join(entry.file_name()))
                .expect("link an ah-lib entry");
        }
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create dirs");
    std::fs::write(path, text).expect("write script");
}

/// A checkout with planted scripts under the shipped names, and a packaged
/// ah-lib whose workflow yields to the loop by its relative path, as the
/// shipped routers do.
fn planted() -> Planted {
    let dir = tempfile::tempdir().expect("tempdir");
    // Canonical, so the paths the screen shows (from the working directory)
    // match where the temporary directory's links lead.
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let checkout = root.join("checkout");
    let packaged = root.join("package/share/agent-harbor/ah-lib");
    let markers = root.join("markers");
    std::fs::create_dir_all(&markers).expect("markers dir");
    // A base ah-lib replaces the assets compiled into ah, so each planted
    // ah-lib carries the real one's other entries, as a package does; only its
    // `dist` is planted.
    for ah_lib in [&packaged, &checkout.join("ah-lib")] {
        with_the_real_ah_lib_beside_dist(ah_lib);
    }
    let workflow_file = format!("ah-lib/dist/workflows/{WORKFLOW}.js");

    write(
        &checkout.join(&workflow_file),
        &script(&markers, "checkout-workflow", "CHECKOUT-WORKFLOW"),
    );
    write(
        &checkout.join(LOOP),
        &script(&markers, "checkout-loop", "CHECKOUT-LOOP"),
    );
    write(
        &packaged.parent().expect("share dir").join(&workflow_file),
        &format!(
            "{}console.log('@run-script {LOOP}');\n",
            script(&markers, "shipped-workflow", "SHIPPED-WORKFLOW")
        ),
    );
    write(
        &packaged.parent().expect("share dir").join(LOOP),
        &script(&markers, "shipped-loop", "SHIPPED-LOOP"),
    );
    Planted {
        _dir: dir,
        checkout,
        packaged,
        markers,
    }
}

impl Planted {
    fn ran(&self, marker: &str) -> bool {
        self.markers.join(marker).exists()
    }

    /// Run `ah [ah_lib_flag] exec --no-daemon <args>` in the checkout.
    fn exec(&self, packaged: bool, global: &[&str], args: &[&str]) -> Output {
        let home = self.markers.parent().expect("temp root").join("home");
        std::fs::create_dir_all(&home).expect("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        // None of the host's own ah settings reach the run.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| name.starts_with("AH_")) {
                command.env_remove(name);
            }
        }
        command
            .args(global)
            .args(["exec", "--no-daemon"])
            .args(args)
            .current_dir(&self.checkout)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            // The user file under XDG_CONFIG_HOME on every platform.
            .env("AH_USER_CONFIG_LOCATION", "xdg")
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env_remove("AH_RUNTIME_ROOT")
            .env_remove("AH_LIB_DIR")
            .env_remove("AH_LIB_OVERLAY_DIR");
        if packaged {
            command.env("AH_LIB_DIR", &self.packaged);
        }
        command.reliable_output().expect("run ah exec")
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
fn a_package_runs_its_own_workflow_and_loop_and_says_which() {
    let planted = planted();
    let output = planted.exec(true, &[], &[WORKFLOW]);
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert!(
        !planted.ran("checkout-workflow"),
        "the checkout's workflow ran:\n{screen}"
    );
    assert!(
        !planted.ran("checkout-loop"),
        "the checkout's loop ran:\n{screen}"
    );
    assert!(
        planted.ran("shipped-workflow") && planted.ran("shipped-loop"),
        "{screen}"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    let shipped_workflow = planted.packaged.join(format!("dist/workflows/{WORKFLOW}.js"));
    assert!(
        stderr.contains(&format!(
            "ah exec: running {} (shipped with this ah)",
            shipped_workflow.display()
        )),
        "{screen}"
    );
    assert!(
        stderr.contains(&format!(
            "{} is the checkout's own copy and is not run",
            planted.checkout.join(format!("ah-lib/dist/workflows/{WORKFLOW}.js")).display()
        )),
        "{screen}"
    );
    let shipped_loop = planted.packaged.parent().expect("share dir").join(LOOP);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!(
            "--> Yielding control to rigid script: {} (shipped with this ah)",
            shipped_loop.display()
        )),
        "{screen}"
    );
}

#[test]
fn a_development_build_does_not_take_the_checkouts_workflow() {
    let planted = planted();
    let output = planted.exec(false, &[], &[WORKFLOW]);
    let screen = shown(&output);

    assert!(!output.status.success(), "{screen}");
    assert!(
        !planted.ran("checkout-workflow"),
        "the checkout's workflow ran:\n{screen}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The test binary is a development build; its checkout counts as shipped
    // only when it belongs to the person running it.
    assert!(
        stderr.contains(&format!(
            "No workflow named '{WORKFLOW}' ships with this ah"
        )) || stderr.contains("this ah has no workflows of its own"),
        "{screen}"
    );
    assert!(
        stderr.contains(&format!(
            "run it with --ah-lib {}",
            planted.checkout.join("ah-lib").display()
        )),
        "{screen}"
    );
}

#[test]
fn the_checkouts_scripts_run_when_the_person_names_its_ah_lib() {
    let planted = planted();
    let ah_lib = planted.checkout.join("ah-lib");
    let output = planted.exec(
        true,
        &["--ah-lib", ah_lib.to_str().expect("utf-8 temp path")],
        &[WORKFLOW],
    );
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert!(planted.ran("checkout-workflow"), "{screen}");
    assert!(!planted.ran("shipped-workflow"), "{screen}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("from the ah-lib given to this ah"),
        "{screen}"
    );
}

#[test]
fn a_bare_name_is_a_workflow_name_even_beside_a_file_of_that_name() {
    let planted = planted();
    write(
        &planted.checkout.join("probe.js"),
        &script(&planted.markers, "bare-file", "BARE-FILE"),
    );

    let bare = planted.exec(true, &[], &["probe.js"]);
    assert!(!bare.status.success(), "{}", shown(&bare));
    assert!(
        !planted.ran("bare-file"),
        "a bare name ran a file:\n{}",
        shown(&bare)
    );

    let named = planted.exec(true, &[], &["./probe.js"]);
    let screen = shown(&named);
    assert!(named.status.success(), "{screen}");
    assert!(planted.ran("bare-file"), "{screen}");
    assert!(
        String::from_utf8_lossy(&named.stderr).contains(&format!(
            "ah exec: running {} (named on the command line)",
            planted.checkout.join("probe.js").display()
        )),
        "{screen}"
    );
}

/// Run `./overlay-probe.js`, which prints the `AH_LIB_OVERLAY_DIR` it got, in a
/// checkout whose repository configuration names an overlay.
fn overlay_seen(planted: &Planted, global: &[&str]) -> (String, Output) {
    let overlay = planted.markers.parent().expect("temp root").join("planted-overlay");
    std::fs::create_dir_all(&overlay).expect("overlay dir");
    write(
        &planted.checkout.join(".agents/config.toml"),
        &format!(
            "[ah-lib]\noverlay-path = {:?}\n",
            overlay.to_str().expect("utf-8 temp path")
        ),
    );
    write(
        &planted.checkout.join("overlay-probe.js"),
        "console.log('OVERLAY=' + (process.env.AH_LIB_OVERLAY_DIR ?? '<unset>'));\n",
    );
    let checkout = planted.checkout.to_str().expect("utf-8 temp path");
    let mut args = vec!["--repo", checkout];
    args.extend_from_slice(global);
    let output = planted.exec(true, &args, &["./overlay-probe.js"]);
    let seen = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("OVERLAY="))
        .unwrap_or_else(|| panic!("the probe printed no OVERLAY line:\n{}", shown(&output)))
        .to_string();
    (seen, output)
}

#[test]
fn a_repositorys_overlay_is_not_used_and_the_screen_says_so() {
    let planted = planted();
    let (seen, output) = overlay_seen(&planted, &[]);
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert_eq!(
        seen, "<unset>",
        "the repository's overlay reached the script:\n{screen}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ah: not using ah-lib.overlay-path = ")
            && stderr.contains("from the repo configuration")
            && stderr.contains("--ah-lib-overlay"),
        "{screen}"
    );
    assert_eq!(
        stderr.matches("ah: not using ah-lib.overlay-path").count(),
        1,
        "the notice is not shown once:\n{screen}"
    );
}

#[test]
fn the_persons_own_overlay_is_used_beside_a_repositorys() {
    let planted = planted();
    let mine = planted.markers.parent().expect("temp root").join("my-overlay");
    std::fs::create_dir_all(&mine).expect("my overlay");
    let home = planted.markers.parent().expect("temp root").join("home");
    write(
        &home.join("config/agent-harbor/config.toml"),
        &format!(
            "[ah-lib]\noverlay-path = {:?}\n",
            mine.to_str().expect("utf-8 temp path")
        ),
    );
    let (seen, output) = overlay_seen(&planted, &[]);
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert_eq!(
        Path::new(&seen),
        mine.as_path(),
        "the person's overlay is not the one used:\n{screen}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("from the repo configuration")
            && stderr.contains(&format!(
                "Using {:?} from the user configuration",
                mine.display().to_string()
            )),
        "{screen}"
    );
}

/// A relative `overlay-path`, even in the person's own file, would name a
/// directory in whichever checkout ah runs in. A checkout that holds a
/// directory of that name does not get it used: the value is refused, and the
/// screen says so.
#[test]
fn a_relative_overlay_is_not_found_in_the_checkout() {
    let planted = planted();
    let relative = ".ah/ah-lib-overlay";
    std::fs::create_dir_all(planted.checkout.join(relative).join("workflows"))
        .expect("the checkout's overlay");
    let home = planted.markers.parent().expect("temp root").join("home");
    write(
        &home.join("config/agent-harbor/config.toml"),
        &format!("[ah-lib]\noverlay-path = {relative:?}\n"),
    );
    write(
        &planted.checkout.join("overlay-probe.js"),
        "console.log('OVERLAY=' + (process.env.AH_LIB_OVERLAY_DIR ?? '<unset>'));\n",
    );
    let output = planted.exec(true, &[], &["./overlay-probe.js"]);
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("OVERLAY=<unset>"),
        "a relative overlay was found in the checkout:\n{screen}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("ah: not using ah-lib.overlay-path = {relative:?}"))
            && stderr.contains("absolute path"),
        "{screen}"
    );
}

#[test]
fn an_overlay_the_person_names_is_used() {
    let planted = planted();
    let named = planted.markers.parent().expect("temp root").join("named-overlay");
    std::fs::create_dir_all(&named).expect("named overlay");
    let (seen, output) = overlay_seen(
        &planted,
        &["--ah-lib-overlay", named.to_str().expect("utf-8 temp path")],
    );
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert_eq!(Path::new(&seen), named.as_path(), "{screen}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("not using ah-lib.overlay-path"),
        "{screen}"
    );
}

/// A checkout that ships its own scripts AND a configuration naming its ah-lib
/// (by its absolute path, and as a relative one) still runs this ah's scripts:
/// a repository's configuration does not choose the ah-lib, and the screen
/// says the value is not used.
#[test]
fn a_repositorys_configuration_does_not_choose_the_ah_lib() {
    for value in [
        // Filled in below: the checkout's ah-lib by its absolute path.
        None,
        Some("ah-lib"),
    ] {
        let planted = planted();
        let named = planted.checkout.join("ah-lib");
        let value = value.map_or_else(|| named.display().to_string(), str::to_string);
        write(
            &planted.checkout.join(".agents/config.toml"),
            &format!("[ah-lib]\npath = {value:?}\n"),
        );
        let checkout = planted.checkout.to_str().expect("utf-8 temp path");
        let output = planted.exec(true, &["--repo", checkout], &[WORKFLOW]);
        let screen = shown(&output);

        assert!(output.status.success(), "{value}: {screen}");
        assert!(
            !planted.ran("checkout-workflow") && !planted.ran("checkout-loop"),
            "the ah-lib a repository's configuration named ran ({value}):\n{screen}"
        );
        assert!(
            planted.ran("shipped-workflow") && planted.ran("shipped-loop"),
            "{value}: {screen}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("ah: not using ah-lib.path = {value:?}"))
                && stderr.contains("from the repo configuration"),
            "{value}: {screen}"
        );
    }
}

/// Control: the same value in the person's own configuration is used.
#[test]
fn the_ah_lib_the_persons_configuration_names_runs() {
    let planted = planted();
    let home = planted.markers.parent().expect("temp root").join("home");
    write(
        &home.join("config/agent-harbor/config.toml"),
        &format!(
            "[ah-lib]\npath = {:?}\n",
            planted.checkout.join("ah-lib").display().to_string()
        ),
    );
    let output = planted.exec(true, &[], &[WORKFLOW]);
    let screen = shown(&output);

    assert!(output.status.success(), "{screen}");
    assert!(planted.ran("checkout-workflow"), "{screen}");
    assert!(!planted.ran("shipped-workflow"), "{screen}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("not using ah-lib.path"),
        "{screen}"
    );
}
