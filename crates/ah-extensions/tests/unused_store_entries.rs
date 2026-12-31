// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the store says of an entry it does not use: a link, a folder whose
//! manifest has another name or is a link, and a folder under a name no
//! Extension can have. The error names the entry and says how it is removed. For
//! a name an Extension can have, the store then has nothing of it. A purge, which
//! does not remove such an entry, says so and changes nothing.
//!
//! No mocks: a real `AH_HOME` with a real store and a real user configuration.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_extensions::manage::{
    TrustPolicy, add_extra, installed_extensions, load_installed_manifest, remove_extra,
};
use ah_extensions::{DirExtensionStore, ExtensionError, ExtensionsScope};
use config_core::paths::Paths;

/// `AH_HOME` is process-wide: the tests run one at a time.
static AH_HOME_LOCK: Mutex<()> = Mutex::new(());

/// A manifest named `name` in the folder `dir`.
fn write_manifest(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir).expect("create the folder");
    std::fs::write(
        dir.join("extension.toml"),
        format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"fixture\"\n"),
    )
    .expect("write the manifest");
}

/// Set `AH_HOME` to a folder below `temp`, with a user configuration that lists
/// `listed`: the store's root and the configuration's paths.
fn home(temp: &Path, listed: &str) -> (PathBuf, Paths) {
    let home = temp.join("ah-home");
    let store = home.join("extensions");
    std::fs::create_dir_all(&store).expect("create the store");
    std::env::set_var("AH_HOME", &home);
    let user = temp.join("user.toml");
    std::fs::write(&user, format!("[extensions]\ndefault = [\"{listed}\"]\n"))
        .expect("write the configuration");
    let paths = Paths {
        system: temp.join("system.toml"),
        user,
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    (store, paths)
}

/// A folder `old+name` with a manifest of that name: no lookup finds it, it
/// cannot be added, and what is read of it is an error that names it.
#[test]
fn an_entry_under_a_name_no_extension_can_have_is_not_used() {
    let _lock = AH_HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let (root, paths) = home(temp.path(), "old+name");
    let entry = root.join("old+name");
    write_manifest(&entry, "old+name");
    let source = temp.path().join("source");
    write_manifest(&source, "old+name");

    let store = DirExtensionStore::new(vec![root]);
    assert_eq!(store.extension_dir("old+name"), None, "a lookup finds it");
    assert!(
        installed_extensions().is_empty(),
        "it is listed as installed"
    );
    let read = load_installed_manifest("old+name");
    assert!(
        matches!(&read, Err(ExtensionError::PassedOver(why))
            if why.contains("\"old+name\" is not the name of an Extension") && why.contains("delete it")),
        "{read:?}"
    );
    let allow = TrustPolicy::from_tokens(Some("allow"), None);
    for from in [None, Some(source.as_path())] {
        let added = add_extra(&paths, "old+name", from, ExtensionsScope::User, &allow);
        assert!(added.is_err(), "it was added from {from:?}");
    }
    assert!(entry.join("extension.toml").is_file());
}

/// Each entry the store passes over is named, with what it is and how it is
/// removed. Once that is done the store has nothing of the name.
#[test]
fn an_entry_passed_over_is_named_with_how_it_is_removed() {
    let _lock = AH_HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let (root, _paths) = home(temp.path(), "toy");
    let entry = root.join("toy");

    let named = |what: &str, is: &str| {
        let read = load_installed_manifest("toy");
        assert!(
            matches!(&read, Err(ExtensionError::PassedOver(why))
                if why.contains(is) && why.contains("delete toy in the Extension store")),
            "{what}: {read:?}"
        );
    };
    let removed = |what: &str| {
        let read = load_installed_manifest("toy");
        assert!(matches!(&read, Ok(None)), "{what}, removed: {read:?}");
    };

    write_manifest(&entry, "other");
    named("a manifest of another name", "a manifest of another name");
    std::fs::remove_dir_all(&entry).expect("delete the folder");
    removed("a manifest of another name");

    #[cfg(unix)]
    {
        let outside = temp.path().join("outside");
        write_manifest(&outside, "toy");
        for target in [outside.clone(), temp.path().join("gone")] {
            std::os::unix::fs::symlink(&target, &entry).expect("link the folder");
            named("a linked folder", "is a link");
            std::fs::remove_file(&entry).expect("delete the link");
            removed("a linked folder");
        }
        std::fs::create_dir_all(&entry).expect("create the folder");
        std::os::unix::fs::symlink(outside.join("extension.toml"), entry.join("extension.toml"))
            .expect("link the manifest");
        named("a linked manifest", "a manifest file of its own");
        std::fs::remove_dir_all(&entry).expect("delete the folder");
        removed("a linked manifest");
    }
}

/// A purge that cannot delete the Extension's files is an error that says why,
/// and changes neither the configuration nor the store: for each entry the
/// store does not use, for one that cannot be read, for a store that cannot be
/// read, and for a name with a version. An Extension of the second root stays
/// when the first cannot be read. Controls: a name the store does not have, and
/// an installed Extension.
#[test]
fn a_purge_that_cannot_delete_the_files_changes_nothing() {
    let _lock = AH_HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let (root, paths) = home(temp.path(), "toy");
    let entry = root.join("toy");
    let second = temp.path().join("ah-home/extras/toy");
    let configured = || std::fs::read_to_string(&paths.user).expect("read the configuration");
    let before = configured();

    let refused = |what: &str, name: &str, why: &str| {
        let purged = remove_extra(&paths, name, ExtensionsScope::User, true);
        let said = purged.as_ref().err().map(|error| format!("{error:#}")).unwrap_or_default();
        assert!(
            said.contains("nothing was changed") && said.contains(why),
            "{what}: {purged:?}"
        );
        assert_eq!(configured(), before, "{what}: the configuration");
    };
    let by_hand = "delete toy in the Extension store";

    write_manifest(&entry, "other");
    refused("a manifest of another name", "toy", by_hand);
    assert!(entry.join("extension.toml").is_file());
    std::fs::remove_dir_all(&entry).expect("delete the folder");
    #[cfg(unix)]
    {
        let outside = temp.path().join("outside");
        write_manifest(&outside, "toy");
        for target in [outside, temp.path().join("gone")] {
            std::os::unix::fs::symlink(&target, &entry).expect("link the folder");
            refused("a linked folder", "toy", by_hand);
            std::fs::remove_file(&entry).expect("delete the link");
        }
    }

    write_manifest(&second, "toy");
    std::fs::write(&entry, "a file, not a folder").expect("write");
    refused("an entry that cannot be read", "toy", "io error reading");
    std::fs::remove_file(&entry).expect("delete the file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&root, mode(0o000)).expect("close the store");
        // A superuser may read it all the same.
        let closed = std::fs::read_dir(&root).is_err();
        if closed {
            refused("a store that cannot be read", "toy", "io error reading");
        }
        std::fs::set_permissions(&root, mode(0o700)).expect("open the store");
    }
    refused(
        "a name with a version",
        "toy@1.0.0",
        "name the Extension alone: toy",
    );
    assert!(second.join("extension.toml").is_file(), "it was deleted");

    let absent = remove_extra(&paths, "absent", ExtensionsScope::User, true);
    assert!(absent.is_ok(), "nothing of the name: {absent:?}");
    let purged = remove_extra(&paths, "toy", ExtensionsScope::User, true);
    assert!(purged.is_ok() && !second.exists(), "installed: {purged:?}");
    assert_ne!(configured(), before, "it is still listed");
}
