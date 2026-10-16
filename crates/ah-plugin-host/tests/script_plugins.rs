// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugins run from their real package (R4): an interpreted plugin whose
//! entry script loads sibling files — `. "$(dirname "$0")/lib.sh"` in shell,
//! `require('./lib')` and `__dirname` in JavaScript, the shape of the
//! JavaScript children X10 slice 2 runs — starts and finds them, and a native
//! plugin sees its real package path as its own executable. The host verifies
//! the executable's digest and executes that very file without relocating it
//! (`src/process/mod.rs`).
//!
//! Unix only: a `#!` script is dispatched to its interpreter by the unix
//! kernel; Windows executes only PE images, and its launch runs the original
//! path under a share-mode lock (nothing to relocate).
//!
//! The JavaScript case needs Node.js. It is not skipped when `node` is
//! missing from `PATH`: it fails, naming what is missing.

#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_plugin_host::{Digest, Knob, OutboundCall};
use serde_json::{Value, json};
use support::*;

/// A shell NDJSON server: answers the fixture runtime's handshake and a
/// `where` probe reporting `$0`, whether the sibling library was loaded, and
/// the working directory.
const SHELL_LIB: &str = r#"LIB_LOADED=yes
serve() {
  while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
    case "$line" in
      *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":"%s","result":{"protocol":"1.0"}}\n' "$id" ;;
      *'"method":"where"'*) printf '{"jsonrpc":"2.0","id":"%s","result":{"script":"%s","lib":"%s","cwd":"%s"}}\n' "$id" "$0" "$LIB_LOADED" "$(pwd)" ;;
    esac
  done
}
"#;

const SHELL_ENTRY: &str = "#!/bin/sh\n. \"$(dirname \"$0\")/lib.sh\"\nserve\n";

const JS_ENTRY: &str = r#"#!/usr/bin/env node
'use strict';
const path = require('path');
const { serve } = require('./lib');
const data = require(path.join(__dirname, 'data.json'));
serve({ script: __filename, dir: __dirname, data: data.marker });
"#;

const JS_LIB: &str = r#"'use strict';
const readline = require('readline');
exports.serve = (info) => {
  const lines = readline.createInterface({ input: process.stdin });
  lines.on('line', (line) => {
    let message;
    try { message = JSON.parse(line); } catch (error) { return; }
    if (message.id === undefined) return;
    let result;
    if (message.method === 'initialize') result = { protocol: '1.0' };
    else if (message.method === 'where') result = Object.assign({ cwd: process.cwd() }, info);
    else return;
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: message.id, result }) + '\n');
  });
  lines.on('close', () => process.exit(0));
};
"#;

/// A package whose `bin/` holds `files`; `entry` is the planned executable.
fn script_package(files: &[(&str, &str, u32)], entry: &str) -> Package {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::Builder::new().prefix("ahph-script-").tempdir().expect("package dir");
    std::fs::create_dir_all(dir.path().join("bin")).expect("bin");
    for (name, body, mode) in files {
        let path = dir.path().join("bin").join(name);
        std::fs::write(&path, body).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(*mode)).expect("chmod");
    }
    let executable = Path::new("bin").join(entry);
    let digest = Digest::of_file(&dir.path().join(&executable)).expect("digest");
    Package {
        dir,
        executable,
        digest,
    }
}

fn canonical(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// Start `package` as plugin `name` with `path_env` as its `PATH`, ask it
/// `method`, stop it. Returns the answer.
async fn ask(
    log: &Arc<TestLog>,
    package: &Package,
    name: &str,
    path_env: &str,
    method: &str,
) -> Value {
    let sink = RecordingSink::new(log);
    let mut child = spec(package, name, "s", &[]);
    child.env.insert("PATH".into(), path_env.into());
    let host = start(
        plan(
            owner("scripts", name),
            policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
            vec![child],
        ),
        &sink,
    );
    let key = key(name, "s");
    let ready = host.wait_ready(&key, SLOW).await.is_some();
    let tail = host
        .stderr_tail(&key)
        .map(|tail| String::from_utf8_lossy(&tail.bytes).into_owned())
        .unwrap_or_default();
    log.line(format!("{name}: ready {ready}; stderr: {tail}"));
    check!(log, ready, "{name} never became ready; stderr: {tail}");
    let answer = host.request(&key, OutboundCall::new(method, json!({})), within(SLOW)).await;
    log.line(format!("{name}: {method} -> {answer:?}"));
    host.shutdown().await;
    answer.unwrap_or_else(|error| panic!("{name}: {method} failed: {error}"))
}

/// A shell plugin that sources a sibling file, and a native plugin, both run
/// from their real package: `$0` / the executable path, the sibling lookup and
/// the working directory all name the package.
#[test]
fn script_and_native_plugins_run_from_their_real_package() {
    run(
        "script_and_native_plugins_run_from_their_real_package",
        TEST_BUDGET,
        |log| async move {
            let shell = script_package(
                &[
                    ("plugin.sh", SHELL_ENTRY, 0o755),
                    ("lib.sh", SHELL_LIB, 0o644),
                ],
                "plugin.sh",
            );
            let answer = ask(&log, &shell, "shell", &dev_path(), "where").await;
            let script = shell.executable_path();
            check!(
                log,
                answer["lib"] == json!("yes"),
                "the sibling library was not loaded: {answer}"
            );
            check!(
                log,
                canonical(answer["script"].as_str().unwrap_or_default())
                    == canonical(&script.display().to_string()),
                "$0 is {} instead of the package's {}",
                answer["script"],
                script.display()
            );
            check!(
                log,
                canonical(answer["cwd"].as_str().unwrap_or_default())
                    == canonical(&shell.dir.path().display().to_string()),
                "working directory {} instead of the package root",
                answer["cwd"]
            );

            let native = package();
            let answer = ask(&log, &native, "native", &dev_path(), "whoami").await;
            let executable = canonical(&native.executable_path().display().to_string());
            check!(
                log,
                canonical(answer["exe"].as_str().unwrap_or_default()) == executable,
                "the native plugin runs from {} instead of {}",
                answer["exe"],
                executable.display()
            );
            check!(
                log,
                canonical(answer["argv0"].as_str().unwrap_or_default()) == executable,
                "argv[0] is {} instead of the planned path",
                answer["argv0"]
            );
            check!(
                log,
                canonical(answer["cwd"].as_str().unwrap_or_default())
                    == canonical(&native.dir.path().display().to_string()),
                "working directory {}",
                answer["cwd"]
            );
        },
    );
}

/// This process's `PATH`, which the development environment populates.
///
/// A plugin fixture must not be started with a hardcoded `/usr/bin:/bin`: a
/// Nix host need not provide anything there (`/bin/sh` and no more), so the
/// shell entry's `dirname` -- or any other coreutil a fixture reaches for --
/// is simply absent, and the plugin dies on its second line. b2e3d1d02 fixed
/// the same mistake in the reaper's fixture shell; these are the rest of it.
fn dev_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

/// The directory of the `node` on this process's `PATH`, if any.
fn node_dir() -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path).find(|dir| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(dir.join("node"))
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
    })
}

/// A JavaScript plugin (`#!/usr/bin/env node`) that `require`s a sibling
/// module and reads a sibling file through `__dirname` starts and answers from
/// its real package. Fails — never skips — when Node.js is not on `PATH`.
#[test]
fn a_javascript_plugin_with_sibling_modules_runs_from_its_real_package() {
    run(
        "a_javascript_plugin_with_sibling_modules_runs_from_its_real_package",
        TEST_BUDGET,
        |log| async move {
            let node = node_dir();
            log.line(format!("node directory: {node:?}"));
            check!(
                log,
                node.is_some(),
                "Node.js (`node`) is not on PATH: this test needs it to run a JavaScript plugin \
                 (the repository's development environment provides it)"
            );
            let node = node.unwrap_or_default();
            let js = script_package(
                &[
                    ("plugin.js", JS_ENTRY, 0o755),
                    ("lib.js", JS_LIB, 0o644),
                    ("data.json", r#"{"marker":"sibling-data"}"#, 0o644),
                ],
                "plugin.js",
            );
            let path_env = format!("{}:{}", node.display(), dev_path());
            let answer = ask(&log, &js, "javascript", &path_env, "where").await;
            let script = js.executable_path();
            check!(
                log,
                answer["data"] == json!("sibling-data"),
                "the sibling file was not found through __dirname: {answer}"
            );
            check!(
                log,
                canonical(answer["script"].as_str().unwrap_or_default())
                    == canonical(&script.display().to_string()),
                "__filename is {} instead of the package's {}",
                answer["script"],
                script.display()
            );
            check!(
                log,
                canonical(answer["dir"].as_str().unwrap_or_default())
                    == canonical(&js.dir.path().join("bin").display().to_string()),
                "__dirname is {}",
                answer["dir"]
            );
        },
    );
}
