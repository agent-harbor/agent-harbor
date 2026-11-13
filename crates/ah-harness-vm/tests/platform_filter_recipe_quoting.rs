// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M16**: the parent `Justfile`'s nextest-filter quoting defect.
//!
//! # The defect
//!
//! `just test-platform -E "not binary(/_pg\$/)"` fails. `just` joins a `*args`
//! variadic into **one raw string with the caller's quotes already stripped**, so
//! by the time any recipe body runs, `{{args}}` is the literal text
//! `-E not binary(/_pg$/)`. Interpolated into a shell command it word-splits into
//! three arguments and nextest is handed `-E not`.
//!
//! This cost a real run on TPWI M15, whose ledger (line 13782) disclosed it and
//! assigned it to M16 as the first milestone working in the parent repo.
//!
//! # Why the obvious fix is not the fix
//!
//! Quoting `{{args}}` at the recipe hop cannot help: **the quoting is lost at the
//! *first* hop**, before any recipe body exists to add quotes back. There is
//! nothing left to re-quote — `{{args}}` is already one flat string with the
//! word boundary and the original quoting indistinguishable.
//!
//! So the fix takes the filter as a **named parameter** (which `just` keeps as a
//! single value) and carries it in the **environment** (which no later recipe hop
//! can word-split), expanding it as a quoted bash array element at the point of
//! use.
//!
//! # Later: the general fix
//!
//! `[positional-arguments]` hands a recipe its arguments as `"$@"` *before*
//! `just` flattens them, which is the hop the reasoning above treats as lost.
//! Every test recipe now forwards `*args` that way (the Justfile's `quote-args`;
//! `scripts/test_just_variadic_args.py` runs them), so `just test-platform -E
//! "<expr>"` works too. `test-platform-filter` stays supported, and this test
//! keeps pinning its environment route.
//!
//! # What this test does, and the one thing it deliberately does not
//!
//! It **measures the mechanism** rather than asserting the Justfile's text is
//! pretty: a real `bash` subprocess runs the broken interpolation and the fixed
//! one over the same filter expression, and the two must disagree — the broken
//! form splits into three arguments, the fixed form stays one. That differential
//! is the calibration: a test that only checked the fixed form would pass against
//! a "fix" that was never needed.
//!
//! It then **audits the Justfile** to pin that it uses that mechanism, so the
//! measured property is the shipped one.
//!
//! It does **not** run `just` itself. Invoking the build system from a unit test
//! would make this test's verdict depend on the platform submodule's presence and
//! on a Postgres gate, and a test that skips under those conditions is worse than
//! no test — it reads green having measured nothing.

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

/// The filter expression that broke on M15. Every hostile feature in one string:
/// a space (word splitting), a `$` (parameter expansion), `/` and `(` `)`.
const FILTER: &str = "not binary(/_pg$/)";

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root canonicalises")
}

/// Run a bash script and return `(exited_successfully, stdout lines, stderr)`.
/// The probes below print their argument list with `printf '%s\n'`, which is the
/// only faithful way to see argv boundaries — and one of them is *expected* to
/// fail, so the status is returned rather than asserted.
fn run(script: &str) -> (bool, Vec<String>, String) {
    let out = Command::new("bash")
        .arg("-c")
        .arg(script)
        .reliable_output()
        .expect("bash is available");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Run a probe that must succeed, and return its argv.
fn argv_from(script: &str) -> Vec<String> {
    let (ok, argv, stderr) = run(script);
    assert!(ok, "probe script failed: {script}\nstderr: {stderr}");
    argv
}

/// The filter expression reaches nextest as ONE argument, and the shape the
/// Justfile used before does not.
#[test]
fn t_platform_filter_recipe_survives_quoting() {
    // ---- 1. the mechanism, measured ----
    //
    // Both probes reproduce the real nesting: the recipe interpolates `{{args}}`
    // into a SINGLE-QUOTED string handed to `bash -c`, so the inner bash is what
    // parses the flattened text.

    // (a1) The BROKEN form on the exact expression that broke M15. `just` has
    //      already flattened `-E "not binary(/_pg$/)"` to the unquoted text
    //      `-E not binary(/_pg$/)`, and the inner bash cannot even PARSE that:
    //      the parentheses are shell metacharacters once the quotes are gone.
    //      So the failure mode is a shell syntax error, not a bad nextest
    //      argument — which is worth knowing, because it means the run dies
    //      before nextest is reached and the error message names neither.
    let flattened = format!("-E {FILTER}");
    let (ok, _, stderr) = run(&format!("printf '%s\\n' {flattened}"));
    assert!(
        !ok,
        "the flattened form must fail — otherwise this test is measuring a defect \
         that does not exist and its verdict is worthless"
    );
    assert!(
        stderr.contains("syntax error"),
        "expected a shell syntax error from the unquoted parentheses, got: {stderr}"
    );

    // (a2) The same defect with a paren-free expression, so the *word-splitting*
    //      half is shown too rather than being hidden behind the parse error.
    //      Here bash parses it happily and nextest is handed `-E` `not`.
    let split_argv = argv_from("printf '%s\\n' -E not test");
    assert_eq!(
        split_argv,
        vec!["-E", "not", "test"],
        "a paren-free filter expression must still split into three arguments"
    );

    // (b) The FIXED form: the expression travels in the environment and is
    //     expanded as a quoted array element.
    let fixed = format!(
        "export AH_NEXTEST_FILTER_EXPR='{FILTER}'; \
         filter_args=(); \
         if [ -n \"${{AH_NEXTEST_FILTER_EXPR:-}}\" ]; then filter_args=(-E \"$AH_NEXTEST_FILTER_EXPR\"); fi; \
         printf '%s\\n' \"${{filter_args[@]}}\""
    );
    let fixed_argv = argv_from(&fixed);
    assert_eq!(
        fixed_argv,
        vec!["-E", FILTER],
        "the filter expression must reach nextest as exactly one argument"
    );

    // (c) And with no filter set, the array contributes nothing — so an unfiltered
    //     run is not silently handed an empty `-E`, which nextest rejects.
    let empty = "unset AH_NEXTEST_FILTER_EXPR; \
                 filter_args=(); \
                 if [ -n \"${AH_NEXTEST_FILTER_EXPR:-}\" ]; then filter_args=(-E \"$AH_NEXTEST_FILTER_EXPR\"); fi; \
                 printf 'ARGC=%s\\n' \"${#filter_args[@]}\"";
    assert_eq!(argv_from(empty), vec!["ARGC=0"]);

    // ---- 2. the Justfile uses that mechanism ----
    let justfile = std::fs::read_to_string(workspace_root().join("Justfile"))
        .expect("the parent Justfile is readable");

    // The filter is a NAMED parameter, not part of `*args`. This is the half that
    // `just` itself provides: a named parameter keeps its spaces.
    assert!(
        justfile.contains("test-platform-filter filter *args:"),
        "the Justfile must expose `test-platform-filter` with the filter as a \
         named parameter, not folded into *args"
    );
    // `quote()` shell-quotes the value for the line that exports it.
    assert!(
        justfile.contains("export AH_NEXTEST_FILTER_EXPR={{quote(filter)}}"),
        "the filter must be exported with just's `quote()` applied"
    );
    // The consuming end expands it as a QUOTED array element. An unquoted
    // `$AH_NEXTEST_FILTER_EXPR` here would re-introduce the very word splitting
    // the whole mechanism exists to avoid, so the quotes are the assertion.
    assert!(
        justfile.contains(r#"filter_args=(-E "$AH_NEXTEST_FILTER_EXPR")"#),
        "the filter must be expanded as a quoted bash array element"
    );
    assert!(
        justfile.contains(r#""${filter_args[@]}""#),
        "the array must be expanded quoted at the nextest call site"
    );
    // A narrowing that nobody can see is the "green suite that ran nothing"
    // failure, so the recipe must announce it.
    assert!(
        justfile.contains("NARROWED by AH_NEXTEST_FILTER_EXPR"),
        "a filtered platform run must announce the narrowing on stderr"
    );

    // ---- 3. the general route: `*args` re-quoted onto the `bash -c` string ----
    // `test-platform-impl` forwards the remaining arguments past `profile` with
    // their quoting intact, so `just test-platform -E '<expr>'` also reaches
    // nextest as one argument. scripts/test_just_variadic_args.py runs it.
    assert!(
        justfile.contains(r#""${filter_args[@]}"'"$(shift; {{quote-args}})""#),
        "test-platform-impl must re-quote its remaining arguments with `quote-args`"
    );
}
