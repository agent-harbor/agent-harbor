// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credential folders of a home folder that every sandbox hides
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2), and the refusal of a
//! launch that names a place in one of them.
//!
//! An empty folder covers each of them inside the sandbox. A command that is
//! to work in such a folder, or is given one, would meet the empty folder, so
//! the launch is refused instead.

use std::path::{Component, Path, PathBuf};

use ah_domain_types::agent_harbor_state::homes_to_hide_in;

use super::ProcessManager;
use crate::Result;
use crate::error::Error;

/// The credential folders, relative to a home folder.
pub const HOME_CREDENTIAL_FOLDERS: &[&str] = &[
    ".ssh",           // SSH keys
    ".gnupg",         // GPG keys
    ".aws",           // AWS credentials
    ".config/gcloud", // Google Cloud credentials
    ".kube",          // Kubernetes credentials
    ".docker",        // Docker credentials
];

/// The home folders whose credential folders a sandbox hides: this process's
/// `HOME`, and the account's own home when that is another directory
/// ([`homes_to_hide_in`]). Every check of a launch asks here, so a further
/// home is added in that list alone.
///
/// # Errors
///
/// When the account's own home cannot be looked up: the launch is refused.
pub fn credential_homes() -> Result<Vec<PathBuf>> {
    let account_home = super::account_home_for_launch()?;
    Ok(homes_to_hide_in(
        &|key| std::env::var_os(key),
        account_home.as_deref(),
    ))
}

/// The credential folders of `homes`, whether they exist or not.
pub fn credential_folders(homes: &[PathBuf]) -> impl Iterator<Item = PathBuf> + '_ {
    homes
        .iter()
        .flat_map(|home| HOME_CREDENTIAL_FOLDERS.iter().map(move |folder| home.join(folder)))
}

/// The credential folder of `homes` that a place is or lies in, or `None`.
///
/// `spellings` are the absolute forms of the one place: as it was named, and
/// with its links resolved. Each is compared with the folder's name and with
/// the folder's own target, since either side can be a link. A folder that
/// cannot be resolved has no target a sandbox could show, so its name decides.
/// A spelling that leads back (`..`) says nothing by its text and is passed
/// over; the resolved one has none.
#[must_use]
pub fn credential_folder_around(spellings: &[PathBuf], homes: &[PathBuf]) -> Option<PathBuf> {
    let leads_back = |path: &Path| path.components().any(|part| part == Component::ParentDir);
    let spellings: Vec<&PathBuf> = spellings.iter().filter(|path| !leads_back(path)).collect();
    credential_folders(homes).find(|folder| {
        let target = folder.canonicalize().ok();
        spellings.iter().any(|path| {
            path.starts_with(folder)
                || target.as_ref().is_some_and(|target| path.starts_with(target))
        })
    })
}

impl ProcessManager {
    /// Refuse a launch whose working directory, or a path it is given, is or
    /// lies in a credential folder of `homes`, by its name or through a link.
    ///
    /// # Errors
    ///
    /// [`Error::Config`], naming the path and the folder.
    pub(super) fn refuse_credential_folders(&self, homes: &[PathBuf]) -> Result<()> {
        let mut places: Vec<PathBuf> = Vec::new();
        match &self.config.working_dir {
            Some(dir) => places.push(dir.into()),
            // The command then starts where this process is.
            None => places.extend(std::env::current_dir().ok()),
        }
        if let Some(fs) = &self.filesystem_config {
            places.extend(fs.working_dir.iter().map(PathBuf::from));
            for (source, target) in fs.bind_mounts.iter().chain(&fs.readonly_bind_mounts) {
                places.push(source.into());
                places.push(target.into());
            }
            places.extend(fs.readonly_paths.iter().map(PathBuf::from));
            places.extend(fs.overlay_paths.iter().map(PathBuf::from));
        }
        for place in places {
            // A path that cannot be resolved cannot be mounted or entered
            // either, so only its name is compared.
            let spellings: Vec<PathBuf> =
                std::path::absolute(&place).into_iter().chain(place.canonicalize()).collect();
            if let Some(folder) = credential_folder_around(&spellings, homes) {
                return Err(Error::Config(format!(
                    "a sandbox cannot show {}: it is or lies in the credential folder {}",
                    place.display(),
                    folder.display()
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NamespaceConfig, ProcessConfig};
    use super::*;
    use crate::scratch_user_env::ScratchUserEnv;

    /// What preparing a launch in a full sandbox says, with `config` and `fs`.
    fn prepared(
        config: ProcessConfig,
        fs: sandbox_fs::FilesystemConfig,
    ) -> std::result::Result<(), String> {
        ProcessManager::with_config(config)
            .with_namespace_config(NamespaceConfig {
                user_ns: true,
                mount_ns: true,
                ..NamespaceConfig::default()
            })
            .with_filesystem_config(fs)
            .prepare_launch()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn text(path: &Path) -> String {
        path.to_str().expect("a UTF-8 path").to_string()
    }

    /// Each way a launch can name a place, tried with a credential folder of a
    /// scratch home and with an ordinary folder of it.
    fn refused_when_named(way: &str, launch: impl Fn(String) -> std::result::Result<(), String>) {
        let user = ScratchUserEnv::new();
        let ordinary = user.home().join("work");
        std::fs::create_dir_all(&ordinary).expect("ordinary folder");
        launch(text(&ordinary)).unwrap_or_else(|error| {
            panic!("{way}: an ordinary folder must be accepted: {error}");
        });
        for folder in HOME_CREDENTIAL_FOLDERS {
            let inner = user.home().join(folder).join("project");
            std::fs::create_dir_all(&inner).expect("credential folder");
            for place in [user.home().join(folder), inner] {
                let said = launch(text(&place)).err().unwrap_or_default();
                assert!(
                    said.contains("it is or lies in the credential folder"),
                    "{way}: a place in {folder} must be refused, got {said:?}"
                );
            }
        }
    }

    #[test]
    #[serial_test::file_serial]
    fn a_working_directory_in_a_credential_folder_is_refused() {
        refused_when_named("working directory", |place| {
            let config = ProcessConfig {
                working_dir: Some(place),
                ..ProcessConfig::default()
            };
            prepared(config, sandbox_fs::FilesystemConfig::default())
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn a_writable_path_in_a_credential_folder_is_refused() {
        refused_when_named("writable path", |place| {
            let fs = sandbox_fs::FilesystemConfig {
                bind_mounts: vec![(place.clone(), place)],
                ..sandbox_fs::FilesystemConfig::default()
            };
            prepared(ProcessConfig::default(), fs)
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn a_read_only_path_in_a_credential_folder_is_refused() {
        refused_when_named("read-only path", |place| {
            let fs = sandbox_fs::FilesystemConfig {
                readonly_paths: vec![place],
                ..sandbox_fs::FilesystemConfig::default()
            };
            prepared(ProcessConfig::default(), fs)
        });
    }

    #[test]
    #[serial_test::file_serial]
    fn an_overlay_in_a_credential_folder_is_refused() {
        refused_when_named("overlay", |place| {
            let fs = sandbox_fs::FilesystemConfig {
                overlay_paths: vec![place],
                ..sandbox_fs::FilesystemConfig::default()
            };
            prepared(ProcessConfig::default(), fs)
        });
    }

    /// The folders of the account's own home count when `HOME` is another
    /// directory: a launch that works in one, or is given one, is refused.
    #[test]
    #[serial_test::file_serial]
    fn a_credential_folder_of_the_accounts_own_home_is_refused_beside_another_home() {
        let user = ScratchUserEnv::new();
        let scratch = tempfile::tempdir().expect("scratch folder");
        let account = scratch.path().canonicalize().expect("resolve the scratch folder");
        let _account = crate::tests::with_account_home(&account);
        assert_eq!(
            credential_homes().expect("both homes"),
            [user.home().to_path_buf(), account.clone()],
            "both homes, HOME first"
        );
        let launches = |place: &Path| {
            let named = text(place);
            let working = ProcessConfig {
                working_dir: Some(named.clone()),
                ..ProcessConfig::default()
            };
            let writable = sandbox_fs::FilesystemConfig {
                bind_mounts: vec![(named.clone(), named.clone())],
                ..sandbox_fs::FilesystemConfig::default()
            };
            let read_only = sandbox_fs::FilesystemConfig {
                readonly_paths: vec![named.clone()],
                ..sandbox_fs::FilesystemConfig::default()
            };
            let overlay = sandbox_fs::FilesystemConfig {
                overlay_paths: vec![named],
                ..sandbox_fs::FilesystemConfig::default()
            };
            [
                (
                    "working directory",
                    prepared(working, sandbox_fs::FilesystemConfig::default()),
                ),
                ("writable", prepared(ProcessConfig::default(), writable)),
                ("read-only", prepared(ProcessConfig::default(), read_only)),
                ("overlay", prepared(ProcessConfig::default(), overlay)),
            ]
        };
        let ordinary = account.join("work");
        std::fs::create_dir_all(&ordinary).expect("ordinary folder");
        for (way, said) in launches(&ordinary) {
            said.unwrap_or_else(|error| {
                panic!("{way}: an ordinary folder must be accepted: {error}");
            });
        }
        for folder in HOME_CREDENTIAL_FOLDERS {
            let place = account.join(folder);
            std::fs::create_dir_all(&place).expect("credential folder");
            for (way, said) in launches(&place) {
                let said = said.err().unwrap_or_default();
                assert!(
                    said.contains("it is or lies in the credential folder"),
                    "{way}: {folder} of the account's home must be refused, got {said:?}"
                );
            }
        }
    }

    /// A launch is refused when the account's home cannot be looked up, and
    /// not when the account has no entry.
    #[test]
    #[serial_test::file_serial]
    fn a_failed_account_lookup_refuses_the_launch() {
        let _user = ScratchUserEnv::new();
        let launch = || {
            prepared(
                ProcessConfig::default(),
                sandbox_fs::FilesystemConfig::default(),
            )
        };
        launch().expect("an account without an entry");
        let _failing = crate::tests::with_failing_account_lookup();
        let said = launch().expect_err("a failed lookup");
        assert!(said.contains("the account's own home"), "{said}");
    }

    /// Either side can be a link: the named place, or the folder in the home.
    #[test]
    fn a_link_does_not_change_the_folder() {
        let scratch = tempfile::tempdir().expect("scratch folder");
        let base = scratch.path().canonicalize().expect("resolve the scratch folder");
        let homes = [base.join("home")];
        let kept = base.join("kept");
        std::fs::create_dir_all(kept.join("project")).expect("the folder's target");
        std::fs::create_dir_all(&homes[0]).expect("home");
        let folder = homes[0].join(HOME_CREDENTIAL_FOLDERS[0]);
        std::os::unix::fs::symlink(&kept, &folder).expect("link");
        assert_eq!(
            credential_folder_around(&[kept.join("project")], &homes),
            Some(folder.clone()),
            "a place in the folder's target must count"
        );
        assert_eq!(
            credential_folder_around(&[folder.join("project"), base.join("other")], &homes),
            Some(folder.clone()),
            "a place named through the folder must count"
        );
        assert_eq!(
            credential_folder_around(&[homes[0].clone(), base.join("other")], &homes),
            None,
            "a folder around it, or beside it, must not count"
        );
        assert_eq!(
            credential_folder_around(&[folder.join("../work"), homes[0].join("work")], &homes),
            None,
            "a name that leads out of the folder again must not count"
        );
    }
}
