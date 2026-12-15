// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the host's own layers come from, and when a test run withholds them.
//!
//! `specs/Configuration.md` §"The managed layer": with `AH_MANAGED_CONFIG`
//! unset, the managed file is `users/<account>.toml` in the system file's
//! directory, keyed by the invoking account's login name, loaded just above
//! the system layer and below every other one. §"Host layers under a test
//! run": under a test run (`NEXTEST` or `AH_TEST_HARNESS` set and not `0`, or
//! a non-empty `AH_TEST_SUITE_RUN_ID`) the loader reads neither the machine's
//! real system file nor the managed file derived from it, while a system file
//! a test points into a temporary tree, and a managed file named with
//! `AH_MANAGED_CONFIG`, are honoured as always.
//!
//! These tests change the process environment, so each is `serial(env)` and
//! puts the whole environment back when it ends, even on failure. No test here
//! reads or writes the machine's real system or managed file: the real system
//! path is only ever handed to the path functions, never to the loader.

mod support;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use config_core::paths::{
    MANAGED_CONFIG_ENV, ManagedConfigSource, Paths, host_layers_withheld, managed_config_path,
    managed_config_path_with_source, system_config_path,
};
use config_core::{Scope, load_all};
use support::{TestLog, logged};

/// The variables that mark a test run (Configuration.md §"Host layers under a
/// test run").
const TEST_RUN_MARKERS: [&str; 3] = ["NEXTEST", "AH_TEST_HARNESS", "AH_TEST_SUITE_RUN_ID"];

/// The whole process environment, put back when dropped: variables the test
/// added are removed, changed or removed ones restored. The crate's own
/// `test_env::EnvSnapshot` is test-only code of the library, which an
/// integration test cannot reach. Only meaningful in a `serial(env)` test.
struct EnvSnapshot(Vec<(OsString, OsString)>);

impl EnvSnapshot {
    fn take() -> Self {
        Self(std::env::vars_os().collect())
    }
}

impl Drop for EnvSnapshot {
    fn drop(&mut self) {
        let saved: HashMap<&OsString, &OsString> =
            self.0.iter().map(|(key, value)| (key, value)).collect();
        for (key, _) in std::env::vars_os() {
            if !saved.contains_key(&key) {
                // SAFETY: serial with every other test that touches the environment.
                unsafe { std::env::remove_var(&key) };
            }
        }
        for (key, value) in &self.0 {
            if std::env::var_os(key).as_ref() != Some(value) {
                // SAFETY: serial with every other test that touches the environment.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }
}

fn set_env(name: &str, value: impl AsRef<OsStr>) {
    // SAFETY: serial with every other test that touches the environment.
    unsafe { std::env::set_var(name, value) };
}

fn unset_env(name: &str) {
    // SAFETY: serial with every other test that touches the environment.
    unsafe { std::env::remove_var(name) };
}

fn write(path: &Path, body: &str) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| format!("{} has no parent", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("mkdir {}: {error}", parent.display()))?;
    std::fs::write(path, body).map_err(|error| format!("write {}: {error}", path.display()))
}

/// A login name in the POSIX portable filename character set, other than `.`
/// and `..`: one the spec's rule plainly names a file for.
fn is_portable_login_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The per-account managed file the spec names beside `system` for the
/// invoking account: `Some(Some(<dir>/users/<login>.toml))`, or `Some(None)`
/// when the account has no login name. `None` (no expectation) for a login
/// name outside the portable set, which the name rule's own unit test covers.
fn spec_account_file(log: &TestLog, system: &Path) -> Option<Option<PathBuf>> {
    match whoami::username() {
        Err(error) => {
            log.line(format!("the invoking account has no login name: {error}"));
            Some(None)
        }
        Ok(name) if is_portable_login_name(&name) => {
            log.line(format!("the invoking account's login name: {name:?}"));
            Some(Some(
                system.parent()?.join("users").join(format!("{name}.toml")),
            ))
        }
        Ok(name) => {
            log.line(format!(
                "login name {name:?} is outside the portable set; not judged"
            ));
            None
        }
    }
}

/// With `AH_MANAGED_CONFIG` unset, the managed file is `users/<account>.toml`
/// beside the system file, keyed by the invoking account's login name, and the
/// loader reads it above the system layer and below the user layer.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#the-managed-layer
#[test]
#[serial_test::serial(env)]
fn the_managed_file_is_the_accounts_file_beside_the_system_file() {
    logged(
        "the_managed_file_is_the_accounts_file_beside_the_system_file",
        |log| {
            let _env = EnvSnapshot::take();
            unset_env(MANAGED_CONFIG_ENV);
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let paths = Paths {
                system: dir.path().join("etc").join("config.toml"),
                user: dir.path().join("user.toml"),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let Some(expected) = spec_account_file(log, &paths.system) else {
                return Ok(());
            };

            let found = managed_config_path_with_source(&paths.system);
            ensure_eq!(
                log,
                found.clone().map(|(path, _)| path),
                expected.clone(),
                "the managed file named for the invoking account"
            );
            ensure_eq!(
                log,
                managed_config_path(&paths.system),
                expected.clone(),
                "managed_config_path agrees with managed_config_path_with_source"
            );
            let Some(managed) = expected else {
                // No login name: no per-account file, and nothing to load.
                return Ok(());
            };
            ensure_eq!(
                log,
                found.map(|(_, source)| source),
                Some(ManagedConfigSource::PerAccountDefault),
                "the managed file's source"
            );

            // The loader reads it: above the system file...
            ensure!(
                log,
                managed.starts_with(dir.path()),
                "the managed file {} is inside the test's directory",
                managed.display()
            );
            write(&paths.system, "editor = \"system\"\n")?;
            write(&managed, "editor = \"managed\"\n")?;
            let resolved = load_all(&paths, None).map_err(|error| format!("{error:#}"))?;
            ensure_eq!(
                log,
                resolved.json["editor"].as_str(),
                Some("managed"),
                "the managed file overrides the system file"
            );
            ensure_eq!(
                log,
                resolved.provenance.winner.get("editor"),
                Some(&Scope::Managed),
                "the value is attributed to the managed layer"
            );
            // ...and below the user file.
            write(&paths.user, "editor = \"user\"\n")?;
            let resolved = load_all(&paths, None).map_err(|error| format!("{error:#}"))?;
            ensure_eq!(
                log,
                resolved.json["editor"].as_str(),
                Some("user"),
                "the user file overrides the managed file"
            );
            Ok(())
        },
    );
}

/// Under a test run, read from the process environment, the machine's real
/// system file and the managed file derived from it are withheld; a system
/// file in a temporary tree and a managed file named by `AH_MANAGED_CONFIG`
/// are not, and outside a test run nothing is.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#host-layers-under-a-test-run
#[test]
#[serial_test::serial(env)]
fn the_hosts_own_layers_are_withheld_only_from_a_test_run() {
    logged(
        "the_hosts_own_layers_are_withheld_only_from_a_test_run",
        |log| {
            let _env = EnvSnapshot::take();
            // Start outside any test run, whichever runner started this test.
            for marker in TEST_RUN_MARKERS {
                unset_env(marker);
            }
            unset_env(MANAGED_CONFIG_ENV);
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let real = system_config_path();
            let temporary = dir.path().join("etc").join("config.toml");
            let named = dir.path().join("managed.toml");

            // THE CONTROL: outside a test run the host's layers are read, and
            // the account's managed file beside the real system file is named.
            ensure!(
                log,
                !host_layers_withheld(&real),
                "outside a test run the real system file {} is read",
                real.display()
            );
            ensure!(
                log,
                !host_layers_withheld(&temporary),
                "outside a test run a temporary system file is read"
            );
            if let Some(expected) = spec_account_file(log, &real) {
                ensure_eq!(
                    log,
                    managed_config_path(&real),
                    expected,
                    "outside a test run, the managed file beside the real system file"
                );
            }

            for (marker, value) in [
                ("NEXTEST", "1"),
                ("AH_TEST_HARNESS", "1"),
                ("AH_TEST_SUITE_RUN_ID", "run-1"),
            ] {
                set_env(marker, value);
                ensure!(
                    log,
                    host_layers_withheld(&real),
                    "with {marker}={value} the real system file {} is withheld",
                    real.display()
                );
                ensure!(
                    log,
                    !host_layers_withheld(&temporary),
                    "with {marker}={value} a system file in a temporary tree is still read"
                );
                ensure_eq!(
                    log,
                    managed_config_path(&real),
                    None,
                    "with {marker}={value}, the managed file beside the real system file"
                );
                // A managed file the test names is honoured as always.
                set_env(MANAGED_CONFIG_ENV, &named);
                ensure_eq!(
                    log,
                    managed_config_path(&real),
                    Some(named.clone()),
                    "with {marker}={value}, the managed file AH_MANAGED_CONFIG names"
                );
                unset_env(MANAGED_CONFIG_ENV);
                unset_env(marker);
            }

            // A marker that is empty, or `0` where the spec says so, marks no
            // test run.
            for (marker, value) in [
                ("NEXTEST", "0"),
                ("AH_TEST_HARNESS", "0"),
                ("NEXTEST", ""),
                ("AH_TEST_HARNESS", ""),
                ("AH_TEST_SUITE_RUN_ID", ""),
            ] {
                set_env(marker, value);
                ensure!(
                    log,
                    !host_layers_withheld(&real),
                    "{marker}={value:?} marks no test run"
                );
                unset_env(marker);
            }
            Ok(())
        },
    );
}
