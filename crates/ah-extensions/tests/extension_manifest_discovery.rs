// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extensions M2: manifest discovery for `extension.toml` in the payload
//! loader, the store and the Marketplace registry.
//!
//! `specs/Extensions.md` §"The Extension Model" names `extension.toml` as the
//! manifest filename. The pre-rebrand `extra.toml` is still read when it is the
//! only manifest, and a directory carrying both is refused rather than resolved
//! by a precedence rule (`ah_config_types::extensions::select_manifest_filename`).
//!
//! Every test writes real Extension trees to a temporary directory and drives
//! the public loader (`load_extension`), store (`DirExtensionStore`) and registry
//! (`Registry::publish` / `verify` / `fetch_verified`) against them. Nothing is
//! mocked; signing uses a deterministic seed so the registry round trip is real
//! Ed25519 verification.

mod support;

use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extensions::store::ref_name;
use ah_extensions::{
    DirExtensionStore, Extension, ExtensionError, ExtensionStore, PublisherIdentity, Registry,
    load_extension,
};

const EXTENSION_TOML: &str = "extension.toml";
const EXTRA_TOML: &str = "extra.toml";

/// A skill-only Extension manifest named `name`.
fn manifest(name: &str) -> String {
    format!(
        "name = '{name}'\nversion = '1.0.0'\ndescription = 'manifest discovery fixture'\n\
         [[skills]]\npath = 'skills/help.md'\n"
    )
}

/// Write an Extension tree at `root` whose manifest is `manifest_file`.
fn write_tree(root: &Path, manifest_file: &str, name: &str) -> std::io::Result<()> {
    fs::create_dir_all(root.join("skills"))?;
    fs::write(root.join("skills/help.md"), b"# Discovery skill\n")?;
    fs::write(root.join(manifest_file), manifest(name))
}

/// An `extension.toml`-only Extension loads through the real payload loader,
/// and a legacy `extra.toml`-only tree with the same bytes loads too, to the
/// same content address: the manifest's filename is not part of its identity,
/// so renaming a manifest never changes what an installed revision pins.
#[test]
fn verify_payload_loader_reads_extension_toml() {
    support::logged("manifest_discovery_reads_extension_toml", |log| {
        let temporary = tempfile::tempdir()?;
        let canonical = temporary.path().join("canonical");
        let legacy = temporary.path().join("legacy");
        write_tree(&canonical, EXTENSION_TOML, "discovery")?;
        write_tree(&legacy, EXTRA_TOML, "discovery")?;

        let from_canonical = load_extension(&canonical)?;
        writeln!(
            log,
            "extension.toml address: {}",
            from_canonical.content_address()
        )?;
        assert_eq!(from_canonical.manifest.name, "discovery");
        assert_eq!(from_canonical.manifest.skills.len(), 1);
        assert_eq!(from_canonical.raw_manifest(), manifest("discovery"));

        let from_legacy = load_extension(&legacy)?;
        writeln!(log, "extra.toml address: {}", from_legacy.content_address())?;
        assert_eq!(
            from_canonical.version_identity(),
            from_legacy.version_identity(),
            "the manifest filename must not change the version identity"
        );

        // The payload is really captured from the extension.toml tree: a
        // different skill body changes the address.
        fs::write(canonical.join("skills/help.md"), b"# Changed skill\n")?;
        assert_ne!(
            load_extension(&canonical)?.content_address(),
            from_legacy.content_address()
        );
        Ok(())
    });
}

/// A directory with both manifests is refused with an error naming both files,
/// whichever of them is the "real" one, and whatever form the second entry has.
#[test]
fn verify_payload_loader_refuses_both_manifests() {
    support::logged("manifest_discovery_refuses_both", |log| {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("both");
        write_tree(&root, EXTENSION_TOML, "both")?;
        fs::write(root.join(EXTRA_TOML), manifest("both"))?;

        let error = load_extension(&root).unwrap_err();
        writeln!(log, "both files: {error:#}")?;
        let ExtensionError::Validation(message) = &error else {
            panic!("expected a validation error, got {error:?}");
        };
        assert!(
            message.contains(EXTENSION_TOML) && message.contains(EXTRA_TOML),
            "the refusal must name both manifests: {message}"
        );

        // A legacy entry that is a directory still counts as present: it cannot
        // be used to make the canonical manifest look unambiguous, or vice versa.
        fs::remove_file(root.join(EXTRA_TOML))?;
        fs::create_dir(root.join(EXTRA_TOML))?;
        let error = load_extension(&root).unwrap_err();
        writeln!(log, "legacy directory: {error:#}")?;
        assert!(matches!(error, ExtensionError::Validation(ref m) if m.contains("ambiguous")));

        // Removing the stray entry makes the tree load again.
        fs::remove_dir(root.join(EXTRA_TOML))?;
        assert_eq!(load_extension(&root)?.manifest.name, "both");
        Ok(())
    });
}

/// With no manifest at all, the loader reports the canonical filename missing
/// as an I/O error (the same typed error as before the rename).
#[test]
fn verify_payload_loader_reports_missing_extension_toml() {
    support::logged("manifest_discovery_missing", |log| {
        let temporary = tempfile::tempdir()?;
        fs::create_dir_all(temporary.path().join("skills"))?;
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "missing manifest: {error:#}")?;
        assert!(matches!(error, ExtensionError::Io { .. }), "got {error:?}");
        assert!(error.to_string().contains(EXTENSION_TOML), "{error}");
        Ok(())
    });
}

/// `extension.toml` is read through the same no-follow capture as every other
/// payload byte: a symlinked manifest is rejected, not followed.
#[cfg(unix)]
#[test]
fn verify_symlinked_extension_toml_is_not_followed() {
    support::logged("manifest_discovery_symlink", |log| {
        let temporary = tempfile::tempdir()?;
        let outside = temporary.path().join("outside.toml");
        fs::write(&outside, manifest("linked"))?;
        let root = temporary.path().join("linked");
        fs::create_dir_all(root.join("skills"))?;
        fs::write(root.join("skills/help.md"), b"# skill\n")?;
        std::os::unix::fs::symlink(&outside, root.join(EXTENSION_TOML))?;

        let error = load_extension(&root).unwrap_err();
        writeln!(log, "symlinked manifest: {error:#}")?;
        // The no-follow open fails (ELOOP) and surfaces as the typed I/O
        // error on the manifest, never as a parse of the link's target.
        assert!(
            matches!(error, ExtensionError::Io { ref path, .. } if path.ends_with(EXTENSION_TOML)),
            "a symlinked manifest must fail its no-follow read, got {error:?}"
        );

        // The symlink still counts as an extension.toml entry, so a legacy
        // manifest beside it is ambiguous rather than silently chosen.
        fs::write(root.join(EXTRA_TOML), manifest("linked"))?;
        let error = load_extension(&root).unwrap_err();
        writeln!(log, "symlink + legacy: {error:#}")?;
        assert!(matches!(error, ExtensionError::Validation(ref m) if m.contains("ambiguous")));
        Ok(())
    });
}

/// Neither manifest name may be claimed by a payload declaration: a skill file
/// named `extension.toml` would become a second manifest once materialized.
#[test]
fn verify_manifest_filenames_are_reserved_payload_paths() {
    support::logged("manifest_discovery_reserved", |log| {
        let temporary = tempfile::tempdir()?;
        for (manifest_file, shadow) in [(EXTRA_TOML, EXTENSION_TOML), (EXTENSION_TOML, EXTRA_TOML)]
        {
            let root = temporary.path().join(format!("reserved-{shadow}"));
            fs::create_dir_all(&root)?;
            fs::write(
                root.join(manifest_file),
                format!(
                    "name = 'reserved'\nversion = '1.0.0'\ndescription = 'd'\n\
                     [[skills]]\npath = '{shadow}'\n"
                ),
            )?;
            let error = load_extension(&root).unwrap_err();
            writeln!(log, "{manifest_file} declaring {shadow}: {error:#}")?;
            assert!(
                format!("{error:#}").contains("reserved payload destination"),
                "a skill named {shadow} must be refused: {error:#}"
            );
        }
        Ok(())
    });
}

/// The store locates an `extension.toml`-only Extension, and what it locates
/// loads through the payload loader.
#[test]
fn verify_store_locates_extension_toml_only_extension() {
    support::logged("manifest_discovery_store", |log| {
        let temporary = tempfile::tempdir()?;
        let primary = temporary.path().join("extensions");
        let legacy_root = temporary.path().join("extras");
        write_tree(&primary.join("modern"), EXTENSION_TOML, "modern")?;
        write_tree(&legacy_root.join("older"), EXTRA_TOML, "older")?;
        fs::create_dir_all(primary.join("empty"))?;

        let store = DirExtensionStore::new(vec![primary.clone(), legacy_root.clone()]);
        let modern = store.extension_dir("modern").expect("extension.toml dir is found");
        assert_eq!(modern, primary.join("modern"));
        assert_eq!(load_extension(&modern)?.manifest.name, "modern");

        let older = ExtensionStore::extension_dir(&store, "older").expect("legacy dir is found");
        assert_eq!(load_extension(&older)?.manifest.name, "older");

        assert!(
            store.extension_dir("empty").is_none(),
            "no manifest, no Extension"
        );
        assert!(store.extension_dir("absent").is_none());
        writeln!(
            log,
            "store resolved {} and {}",
            modern.display(),
            older.display()
        )?;
        Ok(())
    });
}

/// The store finds an Extension by its name alone: what is not one finds nothing,
/// also where a folder of that spelling, or one that a path leads to, has a
/// manifest. A link in the store is no Extension, the folder's spelling is the
/// name's, and so is the name in its manifest.
#[test]
fn verify_store_finds_an_extension_by_its_name_alone() {
    support::logged("manifest_discovery_names", |log| {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("store");
        let outside = temporary.path().join("outside");
        for folder in [
            root.join("modern"),
            root.join("group/nested"),
            root.clone(),
            temporary.path().to_path_buf(),
            outside.clone(),
        ] {
            write_tree(&folder, EXTENSION_TOML, "modern")?;
        }
        write_tree(&root.join("other"), EXTENSION_TOML, "modern")?;
        let long = "a".repeat(65);
        let mut names = vec![
            outside.to_str().expect("a UTF-8 path"),
            "",
            ".",
            "..",
            "../outside",
            "modern/../../outside",
            "group/nested",
            "group\\nested",
            "modern/",
            "\\\\localhost\\share\\modern",
            "C:modern",
            "C:\\modern",
            "Modern",
            "-modern",
            "other",
        ];
        // Folders that a Unix filesystem has under such a name.
        #[cfg(unix)]
        {
            let of_a_folder = [
                "modern:stream",
                "CON",
                "com1",
                "modern.old",
                "modern ",
                "mode\u{202e}rn",
                "mode\u{200b}rn",
                "mode\nrn",
                &long,
            ];
            for name in of_a_folder {
                write_tree(&root.join(name), EXTENSION_TOML, name)?;
            }
            names.extend(of_a_folder);
            let linked = temporary.path().join("linked");
            write_tree(&linked, EXTENSION_TOML, "linked")?;
            std::os::unix::fs::symlink(&linked, root.join("linked"))?;
            names.push("linked");
        }
        #[cfg(not(unix))]
        names.push(&long);

        let store = DirExtensionStore::new(vec![root.clone()]);
        let found: Vec<_> = names
            .iter()
            .filter_map(|name| store.extension_dir(name).map(|dir| (name, dir)))
            .collect();
        writeln!(log, "{} names, found {found:?}", names.len())?;
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(store.extension_dir("modern"), Some(root.join("modern")));
        assert_eq!(store.extension_names(), ["modern"]);

        // The store itself may be a link, and only an Extension's name is told
        // to be one.
        #[cfg(unix)]
        {
            let whole = temporary.path().join("whole");
            std::os::unix::fs::symlink(&root, &whole)?;
            std::os::unix::fs::symlink(&outside, root.join("a link"))?;
            std::os::unix::fs::symlink(temporary.path().join("gone"), root.join("dangling"))?;
            let store = DirExtensionStore::new(vec![whole.clone()]);
            assert_eq!(store.extension_dir("modern"), Some(whole.join("modern")));
            assert!(load_extension(whole.join("modern")).is_ok());
            assert_eq!(store.unused_links(), ["dangling", "linked"]);

            // One root's folder is found although another root has a link.
            let linked = temporary.path().join("legacy");
            write_tree(&linked.join("linked"), EXTENSION_TOML, "linked")?;
            let store = DirExtensionStore::new(vec![root.clone(), linked.clone()]);
            assert_eq!(store.extension_dir("linked"), Some(linked.join("linked")));
            assert_eq!(store.unused_links(), ["dangling"]);
        }
        Ok(())
    });
}

/// A folder of the store whose manifest is a link is no Extension's folder,
/// wherever the link leads; the same folder with the manifest itself is one.
#[cfg(unix)]
#[test]
fn verify_the_store_takes_no_linked_manifest() {
    support::logged("manifest_discovery_linked_in_store", |log| {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("store");
        write_tree(&root.join("linked"), EXTENSION_TOML, "linked")?;
        let outside = temporary.path().join("outside.toml");
        fs::rename(root.join("linked").join(EXTENSION_TOML), &outside)?;
        std::os::unix::fs::symlink(&outside, root.join("linked").join(EXTENSION_TOML))?;
        write_tree(&root.join("plain"), EXTENSION_TOML, "plain")?;
        let store = DirExtensionStore::new(vec![root.clone()]);

        let linked = store.extension_dir("linked");
        writeln!(log, "linked manifest: {linked:?}")?;
        assert_eq!(linked, None, "a linked manifest is not followed");
        assert!(!store.extension_names().contains(&"linked".to_string()));
        assert_eq!(store.extension_dir("plain"), Some(root.join("plain")));
        Ok(())
    });
}

/// A folder of the store whose manifest cannot be parsed, or cannot be read,
/// is found by its name, and the loader refuses it and says why.
#[test]
fn verify_a_manifest_the_loader_cannot_take_is_refused() {
    support::logged("manifest_discovery_unreadable", |log| {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().join("store");
        write_tree(&root.join("garbled"), EXTENSION_TOML, "garbled")?;
        fs::write(
            root.join("garbled").join(EXTENSION_TOML),
            b"name = [unclosed\n",
        )?;
        write_tree(&root.join("closed"), EXTENSION_TOML, "closed")?;
        let closed = root.join("closed").join(EXTENSION_TOML);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o000))?;
        }
        let store = DirExtensionStore::new(vec![root.clone()]);

        let mut cases = vec!["garbled"];
        // A process that reads the file anyway (a superuser) has no unreadable one.
        if fs::read(&closed).is_err() {
            cases.push("closed");
        }
        for name in cases {
            let dir = store.extension_dir(name);
            writeln!(log, "{name}: {dir:?}")?;
            assert_eq!(dir, Some(root.join(name)), "{name} is found by its name");
            let error = load_extension(root.join(name)).unwrap_err();
            writeln!(log, "{name}: {error:#}")?;
        }
        Ok(())
    });
}

/// A reference that is not `name[@version]` gives no name, and a manifest has no
/// other name than a reference can give.
#[test]
fn verify_only_a_name_is_read_from_a_reference() {
    for (reference, name) in [
        ("modern", "modern"),
        (" modern@1.0.0 ", "modern"),
        ("Repo_Skill-2", "Repo_Skill-2"),
    ] {
        assert_eq!(ref_name(reference).as_deref(), Some(name), "{reference:?}");
    }
    let read: Vec<_> = [
        "",
        "@1.0.0",
        "modern@",
        "/modern",
        "../modern",
        "../modern@1.0.0",
        "group/modern",
        "modern.old",
        "my modern",
        "nul",
        "_modern",
    ]
    .into_iter()
    .filter(|reference| ref_name(reference).is_some())
    .collect();
    assert!(read.is_empty(), "{read:?}");

    assert!(Extension::from_str(&manifest("Repo_Skill-2")).is_ok());
    let error = Extension::from_str(&manifest("my modern")).expect_err("no name");
    assert!(error.to_string().contains("my modern"), "{error}");
}

/// Publishing an `extension.toml` source writes a signed artifact that keeps
/// the `extension.toml` name, lists as a complete version, verifies, and
/// materializes back as `extension.toml`. A legacy `extra.toml` artifact is
/// still listed and verified alongside it.
#[test]
fn verify_marketplace_round_trip_preserves_extension_toml() {
    support::logged("manifest_discovery_marketplace", |log| {
        let temporary = tempfile::tempdir()?;
        let market = temporary.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::from_seed("discovery-publisher", [42; 32]);

        let modern_source = temporary.path().join("modern-src");
        write_tree(&modern_source, EXTENSION_TOML, "modern")?;
        let published =
            registry.publish(&load_extension(&modern_source)?, &modern_source, &publisher)?;
        writeln!(log, "published {}", published.artifact_dir.display())?;
        assert!(published.artifact_dir.join(EXTENSION_TOML).is_file());
        assert!(!published.artifact_dir.join(EXTRA_TOML).exists());

        let legacy_source = temporary.path().join("legacy-src");
        write_tree(&legacy_source, EXTRA_TOML, "older")?;
        let legacy =
            registry.publish(&load_extension(&legacy_source)?, &legacy_source, &publisher)?;
        assert!(legacy.artifact_dir.join(EXTRA_TOML).is_file());
        assert!(!legacy.artifact_dir.join(EXTENSION_TOML).exists());

        assert_eq!(registry.versions("modern"), vec!["1.0.0".to_string()]);
        assert_eq!(registry.versions("older"), vec!["1.0.0".to_string()]);
        let catalog: Vec<String> =
            registry.list_published()?.into_iter().map(|entry| entry.name).collect();
        assert_eq!(catalog, vec!["modern".to_string(), "older".to_string()]);

        let fetched = temporary.path().join("fetched");
        let verified = registry.fetch_verified("modern", "1.0.0", &fetched)?;
        assert_eq!(verified.identity(), &published.identity);
        assert!(fetched.join(EXTENSION_TOML).is_file());
        assert!(!fetched.join(EXTRA_TOML).exists());
        assert_eq!(
            load_extension(&fetched)?.version_identity(),
            published.identity
        );

        // A second manifest planted in a published artifact makes the version
        // incomplete instead of letting either file win.
        fs::write(published.artifact_dir.join(EXTRA_TOML), manifest("modern"))?;
        assert!(registry.versions("modern").is_empty());
        let error = registry.verify("modern", "1.0.0").unwrap_err();
        writeln!(log, "planted second manifest: {error:#}")?;
        assert!(format!("{error:#}").contains("ambiguous"), "{error:#}");
        Ok(())
    });
}
