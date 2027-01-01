// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether this process's own places let it start sandbox jobs and operations
//! (`specs/REST-Service/Direct-Sandbox-Launch.md` § Server settings that stop
//! every launch).
//!
//! [`launch_refusal`] is the one decision. Every sandbox job passes it in
//! [`crate::sandbox_jobs::SandboxJobManager::create`], and every operation that
//! runs a program (`script`, `workflow`) in
//! [`crate::operation_execution::sandbox_for`] on the server that runs it, or in
//! [`crate::operation_execution::sandbox_on_this_host`] on the enrolled executor
//! that does.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Variables that keep a server from starting sandbox jobs and operations when
/// they are set, to whatever value.
const REFUSED_WHEN_SET: [&str; 3] = [
    "AH_USER_CONFIG_LOCATION",
    "AH_CHAT_HISTORY_KEY_FILE",
    "AH_RECORDINGS_DIR",
];

/// Refused too, unless it has its default value.
const CONFIG_HOME: &str = "XDG_CONFIG_HOME";

/// Why this process, a server or an enrolled executor, starts no sandbox job
/// and no operation's program, or `None` when it does. The sentence names the
/// setting and what to do, never its value.
pub fn launch_refusal() -> Option<String> {
    if let Some(name) = refused_variable(|name| std::env::var_os(name)) {
        return Some(format!(
            "{name} is set for the process that would run this (a server or an enrolled \
             executor), which then starts no sandbox jobs and no script or workflow operations; \
             unset it for that process and restart it"
        ));
    }
    registry_is_configured().then(|| {
        "credentials.storage-path is set in the configuration of the process that would run this \
         (a server or an enrolled executor), or a configuration file that may set it cannot be \
         used; that process then starts no sandbox jobs and no script or workflow operations; \
         remove the setting or repair the file"
            .to_string()
    })
}

/// The first variable of `env`, the server's environment, that refuses.
fn refused_variable(env: impl Fn(&str) -> Option<OsString>) -> Option<&'static str> {
    // The home the configuration's own lookup uses (`config_core::paths`).
    let home = || {
        ["HOME", "USERPROFILE"]
            .into_iter()
            .find_map(|name| env(name).filter(|home| !home.is_empty()))
    };
    if env(CONFIG_HOME).is_some_and(|value| !is_default_config_home(&value, home())) {
        return Some(CONFIG_HOME);
    }
    REFUSED_WHEN_SET.into_iter().find(|name| env(name).is_some())
}

/// Whether `value` is `.config` in the server's `home`, spelled out, with or
/// without a slash at its end. A path that only leads there is another value,
/// and without an absolute `home` there is no default.
fn is_default_config_home(value: &OsStr, home: Option<OsString>) -> bool {
    let Some(home) = home.map(PathBuf::from).filter(|home| home.is_absolute()) else {
        return false;
    };
    let mut default = home.join(".config").into_os_string();
    if value == default.as_os_str() {
        return true;
    }
    default.push("/");
    value == default.as_os_str()
}

/// Whether the host's configuration says where the credential registry is, or
/// has a file that may say so and can't be used.
fn registry_is_configured() -> bool {
    use config_core::LayerLoadErrorKind;

    let paths = config_core::paths::discover_paths(None);
    let Ok(resolved) = config_core::load_all(&paths, None) else {
        return true;
    };
    let configured = resolved.json.get("credentials").is_some_and(|section| {
        !section.is_null()
            && (!section.is_object()
                || section.get("storage-path").is_some_and(|path| !path.is_null()))
    });
    configured
        || resolved.layer_errors.iter().any(|error| match error.kind {
            // An unreadable system file is the administrator's, and stops
            // nobody, as for every other key.
            LayerLoadErrorKind::Unreadable => error.scope != config_core::Scope::System,
            LayerLoadErrorKind::Invalid | LayerLoadErrorKind::ValueIgnored => {
                std::fs::read_to_string(&error.path).map_or(true, |text| {
                    text.contains("storage-path") || text.contains("storage_path")
                })
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::EnvSnapshot;

    /// `XDG_CONFIG_HOME` is let through unset and with its default value alone;
    /// the other variables are refused whenever they are set.
    ///
    /// Falsifying mutations: a link to the default counts as the default; an
    /// empty value counts as unset; a missing home is guessed.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_default_configuration_folder_is_let_through() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let default = home.join(".config");
        std::fs::create_dir_all(&default).unwrap();
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&default, &link).unwrap();
        let refused = |name: &str, value: &OsStr, home: Option<&OsStr>| {
            refused_variable(|asked| match asked {
                "HOME" => home.map(OsStr::to_os_string),
                _ => (asked == name).then(|| value.to_os_string()),
            })
        };
        let own = Some(home.as_os_str());

        assert_eq!(refused("OTHER", OsStr::new("x"), own), None, "unset");
        assert_eq!(refused(CONFIG_HOME, default.as_os_str(), own), None);
        let mut with_slash = default.clone().into_os_string();
        with_slash.push("/");
        assert_eq!(refused(CONFIG_HOME, &with_slash, own), None);

        for other in [
            dir.path().join("elsewhere"),
            link,
            home.join("folder/../.config"),
            PathBuf::from(".config"),
            PathBuf::new(),
        ] {
            assert_eq!(
                refused(CONFIG_HOME, other.as_os_str(), own),
                Some(CONFIG_HOME),
                "{other:?}"
            );
        }
        for no_home in [None, Some(OsStr::new("")), Some(OsStr::new("home"))] {
            assert_eq!(
                refused(CONFIG_HOME, default.as_os_str(), no_home),
                Some(CONFIG_HOME),
                "{no_home:?}"
            );
        }
        for name in REFUSED_WHEN_SET {
            for value in [default.as_os_str(), OsStr::new("")] {
                assert_eq!(refused(name, value, own), Some(name), "{value:?}");
            }
        }
    }

    /// A configuration that says where the credential registry is refuses, in
    /// the user's file and in the managed one, and so does a broken file that
    /// mentions it. One that says nothing of it does not.
    ///
    /// Falsifying mutations: the configuration is not looked at; a broken file
    /// counts as one that says nothing.
    #[test]
    #[serial_test::serial(env)]
    fn a_configured_credential_registry_refuses() {
        let _env = EnvSnapshot::take();
        let dir = tempfile::tempdir().unwrap();
        let (user, managed) = (
            dir.path().join("config.toml"),
            dir.path().join("managed.toml"),
        );
        std::env::set_var("AH_HOME", dir.path());
        std::env::set_var("AH_MANAGED_CONFIG", &managed);
        for name in REFUSED_WHEN_SET.into_iter().chain([CONFIG_HOME]) {
            std::env::remove_var(name);
        }
        assert_eq!(launch_refusal(), None, "no configuration");

        let place = toml::Value::String(dir.path().join("registry").display().to_string());
        let sets_it = format!("[credentials]\nstorage-path = {place}\n");
        for file in [&user, &managed] {
            for (text, refuses) in [
                ("[credentials]\n", false),
                (sets_it.as_str(), true),
                ("[credentials\nstorage-path = 1\n", true),
            ] {
                std::fs::write(file, text).unwrap();
                let refusal = launch_refusal();
                assert_eq!(refusal.is_some(), refuses, "{text}: {refusal:?}");
                if let Some(refusal) = refusal {
                    assert!(refusal.contains("credentials.storage-path"), "{refusal}");
                    assert!(
                        !refusal.contains(&*dir.path().to_string_lossy()),
                        "{refusal}"
                    );
                }
            }
            std::fs::remove_file(file).unwrap();
        }
    }
}
