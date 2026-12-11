// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures for the install-continuity tests: an Extension store under its
//! own `AH_HOME`, a configured publisher trust root that pins two publishers
//! (so trust is never what refuses an install here), and helpers that publish
//! versions into named registries and install from them under the strict
//! policy (`refuse`, `require-signature = true`).
#![allow(dead_code)] // Each test binary uses a different subset.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ah_extensions::manage::{
    ExtensionsScope, MutationOutcome, TrustPolicy, UnsignedDisposition, install_extra,
};
use ah_extensions::provenance::ExtensionProvenance;
use ah_extensions::{PublisherIdentity, Registry, TrustRootScope, load_extension, pin_publisher};
use config_core::paths::Paths;

/// Serializes the tests of one binary: `cargo test` runs them on threads of
/// one process, and the store root is read from `AH_HOME` at each call.
static AH_HOME_LOCK: Mutex<()> = Mutex::new(());

/// The strict policy: only a pinned or first-party publisher installs.
pub fn strict() -> TrustPolicy {
    TrustPolicy {
        unsigned: UnsignedDisposition::Refuse,
        require_signature: true,
    }
}

pub struct World {
    _guard: MutexGuard<'static, ()>,
    pub root: PathBuf,
    pub cfg: Paths,
    /// The publisher that installs first.
    pub acme: PublisherIdentity,
    /// Another publisher, pinned too: trusted, but not the installed one.
    pub mallory: PublisherIdentity,
}

impl World {
    pub fn new(root: &Path) -> Self {
        let guard = AH_HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("AH_HOME", &home);
        for dir in ["org", "repo/.agents"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let cfg = Paths {
            system: root.join("org/config.toml"),
            user: home.join("config.toml"),
            repo: Some(root.join("repo/.agents/config.toml")),
            repo_user: Some(root.join("repo/.agents/config.user.toml")),
            cli_config: None,
        };
        let acme = PublisherIdentity::from_seed("acme", [51; 32]);
        let mallory = PublisherIdentity::from_seed("mallory", [52; 32]);
        for publisher in [&acme, &mallory] {
            pin_publisher(&cfg, TrustRootScope::User, &publisher.designation()).unwrap();
        }
        Self {
            _guard: guard,
            root: root.to_path_buf(),
            cfg,
            acme,
            mallory,
        }
    }

    /// The registry directory named `market`.
    pub fn market(&self, market: &str) -> PathBuf {
        self.root.join("markets").join(market)
    }

    /// Publish `name@version`, signed by `publisher`, into registry `market`.
    pub fn publish(
        &self,
        market: &str,
        name: &str,
        version: &str,
        publisher: &PublisherIdentity,
    ) -> anyhow::Result<()> {
        let src = self
            .root
            .join("sources")
            .join(format!("{name}-{version}-{}", publisher.publisher_id()));
        write_extension(&src, name, version);
        Registry::new(self.market(market)).publish(&load_extension(&src)?, &src, publisher)?;
        Ok(())
    }

    /// `ah extensions install <spec> --marketplace <market>` under the strict
    /// policy.
    pub fn install(&self, spec: &str, market: &str) -> anyhow::Result<MutationOutcome> {
        install_extra(
            &self.cfg,
            spec,
            None,
            ExtensionsScope::User,
            Some(&self.market(market)),
            &strict(),
        )
    }

    /// The installed `name`'s recorded publisher and version.
    pub fn installed(&self, name: &str) -> (Option<String>, Option<String>) {
        let dir = ah_extensions::extensions_store_root().join(name);
        let Some(provenance) = ExtensionProvenance::load_from_store_dir(&dir) else {
            return (None, None);
        };
        let version = provenance.version_identity.as_deref().and_then(|identity| {
            identity
                .strip_prefix(&format!("{name}@"))
                .and_then(|rest| rest.rsplit_once("+blake3:"))
                .map(|(version, _)| version.to_string())
        });
        (provenance.publisher_id, version)
    }
}

/// Write an Extension source `name@version` with a version-unique skill.
pub fn write_extension(dir: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"a test Extension\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join(format!("skills/{name}.md")),
        format!("# {name} {version}\n"),
    )
    .unwrap();
}
