// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The schema-template run of a ZCode binary reads no `.env` it does not own.
//!
//! fleet-review-1, finding 5: `schema_template_from_binary` ran the binary
//! in a scratch directory under the shared temporary directory with a
//! cleared environment, but with no `.env` guard. ZCode loads the nearest
//! `.env` walking up from its working directory (`findDotenv` in
//! `apps/zcode-cli/packages/cli/src/env.ts`, tag `v4.0.0`), so it read
//! `/tmp/.env`, which any local user can create: a malformed one failed
//! every template build (the traced denial of service), and one with keys
//! filled every variable the run left unset — its session store among them.
//! The run now starts in a private directory that holds an empty `.env` of
//! its own — the nearest one, so ZCode looks no further — and gets the
//! launch's pinned variables, which a `.env` never replaces.
//!
//! The test points `TMPDIR` at a directory every user can write (as `/tmp`)
//! holding a planted `.env`, and runs a stand-in for the binary that records
//! the `.env` ZCode would load (the nearest regular file named `.env` up the
//! tree, as `findDotenv` looks for it) and the environment it was given. It
//! is its own test binary because it changes this process's `TMPDIR`.
//! Hermetic: no `zcode` binary runs; the full output goes to a log file named
//! on failure.
#![cfg(all(unix, feature = "zcode"))]

use ah_agents::zcode_session::schema_template_from_binary;
use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What the planted `.env` sets: a session store outside the run's home and
/// a Bash start-up file.
const PLANTED: &str =
    "ZCODE_SESSION_DB_PATH=/nonexistent/planted.sqlite\nBASH_ENV=/nonexistent/planted.sh\n";

/// A per-test log holding the full output; failures are collected and the
/// test fails at the end naming the first one and the log (with its size).
struct TestLog {
    path: PathBuf,
    failures: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self {
            path,
            failures: Vec::new(),
        }
    }

    fn record(&self, section: &str, text: &str) {
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    fn check(&mut self, condition: bool, message: &str) {
        if !condition {
            self.record("FAILURE", message);
            self.failures.push(message.to_owned());
        }
    }

    fn finish(self) {
        if self.failures.is_empty() {
            return;
        }
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} check(s) failed, the first: {} (all of them in the full log: {}, {size} bytes)",
            self.failures.len(),
            self.failures[0],
            self.path.display()
        );
    }
}

/// A stand-in for the ZCode binary at `dir/zcode`: it writes the nearest
/// regular `.env` up the tree from its working directory and that file's
/// size into `found`, its environment into `env`, and then answers as
/// ZCode does for an absent session.
fn stand_in(dir: &Path, found: &Path, env: &Path) -> PathBuf {
    let script = dir.join("zcode");
    let body = format!(
        "#!/bin/sh\n\
         d=$(pwd)\n\
         nearest=\n\
         while :; do\n\
         \x20 if [ -f \"$d/.env\" ]; then nearest=\"$d/.env\"; break; fi\n\
         \x20 [ \"$d\" = / ] && break\n\
         \x20 d=$(dirname \"$d\")\n\
         done\n\
         {{ echo \"cwd=$(pwd)\"; echo \"nearest=$nearest\";\n\
         \x20 if [ -n \"$nearest\" ]; then echo \"size=$(wc -c < \"$nearest\" | tr -d ' ')\"; fi; }} > '{found}'\n\
         env > '{env}'\n\
         echo 'Session not found: ah-schema-template'\n\
         exit 1\n",
        found = found.display(),
        env = env.display(),
    );
    std::fs::write(&script, body).expect("write the stand-in");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
    script
}

fn key_values(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The defect: with `TMPDIR` a directory every user can write that holds a
/// planted `.env`, the run's nearest `.env` was the planted one at the base,
/// and the run had no pinned variables. After the fix the nearest `.env` is
/// an empty one in the run's own working directory, and the session store
/// and endpoint variables carry the launch's pinned values.
#[test]
fn zcode_schema_template_run_loads_no_dotenv_above_its_private_directory() {
    let mut log =
        TestLog::new("zcode_schema_template_run_loads_no_dotenv_above_its_private_directory");
    let root = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("temporary root");
    let shared = root.path().join("shared-tmp");
    let bin = root.path().join("bin");
    for dir in [&shared, &bin] {
        std::fs::create_dir_all(dir).expect("create a fixture directory");
    }
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777))
        .expect("open the shared directory to every user, as /tmp");
    let planted = shared.join(".env");
    std::fs::write(&planted, PLANTED).expect("plant the .env");
    let found = root.path().join("found.txt");
    let env = root.path().join("env.txt");
    let binary = stand_in(&bin, &found, &env);
    // Edition 2021: `set_var` is safe. This binary holds only this test.
    std::env::set_var("TMPDIR", &shared);

    let result = schema_template_from_binary(&binary, Duration::from_secs(60));
    log.record("result", &format!("{result:?}"));

    let found = std::fs::read_to_string(&found).unwrap_or_default();
    log.record("the .env ZCode would load", &found);
    let found = key_values(&found);
    let cwd = found.get("cwd").cloned().unwrap_or_default();
    let nearest = found.get("nearest").cloned().unwrap_or_default();
    log.check(
        !cwd.is_empty(),
        "the stand-in ran and reported its working directory",
    );
    log.check(
        Path::new(&nearest) != planted,
        &format!(
            "the run loads the planted {} (any local user can write it)",
            planted.display()
        ),
    );
    log.check(
        !cwd.is_empty() && Path::new(&nearest) == Path::new(&cwd).join(".env"),
        &format!("the nearest .env is {nearest:?}, not the run's own in {cwd:?}"),
    );
    log.check(
        found.get("size").map(String::as_str) == Some("0"),
        &format!("the run's own .env is empty: {:?}", found.get("size")),
    );

    let listing = std::fs::read_to_string(&env).unwrap_or_default();
    log.record("environment", &listing);
    let env = key_values(&listing);
    let home = env.get("HOME").cloned().unwrap_or_default();
    log.check(!home.is_empty(), "the run has a HOME");
    let store = Path::new(&home).join(".zcode/cli/db/db.sqlite");
    for name in ["ZCODE_SESSION_DB_PATH", "ZCODE_SESSION_DB"] {
        log.check(
            env.get(name).map(PathBuf::from) == Some(store.clone()),
            &format!(
                "{name} is pinned to the run's own store {}: {:?}",
                store.display(),
                env.get(name)
            ),
        );
    }
    for name in [
        "ZCODE_BASE_URL",
        "ZCODE_ENDPOINT_ORIGIN",
        "ZCODE_CREDENTIAL_SECRET",
    ] {
        log.check(
            env.get(name).map(String::as_str) == Some(""),
            &format!("{name} is pinned empty: {:?}", env.get(name)),
        );
    }
    log.check(!env.contains_key("BASH_ENV"), "the run gets no BASH_ENV");
    log.finish();
}
