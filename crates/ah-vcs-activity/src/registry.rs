// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **author registry** (`specs/VCS-Activity-Metrics.md` § "The
//! registry"; milestone VAM-M3): which author each feature belongs to, and
//! the resolution of a commit's features to one author.
//!
//! **Sources**, highest precedence first ([`Source`]):
//!
//! 1. **Configuration**: `[vcs-activity-metrics.authors.<key>]` in host
//!    files (`ah_config_types::vcs_activity_metrics::ConfiguredAuthor`).
//! 2. **Self**: the daemon user's own `user.email` and `user.signingkey`
//!    from their global Git configuration ([`read_self_identity`]), as the
//!    author `self` unless a configured author already owns them.
//! 3. **CLI**: what `ah vcs-activity authors add|link` stored
//!    (`ah_local_db::VcsAuthorStore`).
//! 4. **Forge import** (VAM-M4): stored the same way, source `forge`.
//!
//! The configuration and self sources are read from where they live each
//! time the registry is built (every pass, and every `ah vcs-activity
//! authors` command), never copied into the database, so an edit there
//! takes effect at once and leaves no stale row. A feature two sources
//! assign to different authors goes to the higher source; the lower
//! assignment is kept as a [`ShadowedFeature`] for `ah vcs-activity authors
//! conflicts`.
//!
//! **Resolution** ([`Registry::resolve`]): a commit's features are looked up
//! in the order `ssh_key`, `openpgp_key`, `forge_account`, `email`; the
//! first that belongs to an author decides. When a later feature belongs to
//! another author, the commit is an identity conflict, counted in
//! `ah_vcs_activity_identity_conflicts`. OpenPGP keys match by key id
//! ([`openpgp_key_id`]), so a signature carrying only an issuer key id finds
//! a registered fingerprint, and the reverse.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_config_types::vcs_activity_metrics::{
    ConfiguredAuthor, MAX_AUTHOR_KEY_LEN, is_author_key, normalize_email, normalize_openpgp_key,
    openpgp_key_id,
};
use ah_local_db::{VcsAuthorFeatureRecord, VcsAuthorRecord};
use ah_repository_fetcher::GitRunner;
use serde::{Deserialize, Serialize};

use crate::identity::{
    FeatureKind, SigningKey, forge_account_of_email, ssh_fingerprint_of_public_key,
};

/// The author key of the self source.
pub const SELF_AUTHOR: &str = "self";

/// A source of the registry, in precedence order (the first wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// `[vcs-activity-metrics.authors.<key>]`.
    Config,
    /// The user's global `user.email` and `user.signingkey`.
    #[serde(rename = "self")]
    SelfIdentity,
    /// `ah vcs-activity authors add|link`.
    Cli,
    /// The forge import (VAM-M4).
    Forge,
}

impl Source {
    /// The stored spelling (`config`, `self`, `cli`, `forge`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::SelfIdentity => "self",
            Self::Cli => "cli",
            Self::Forge => "forge",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Config, Self::SelfIdentity, Self::Cli, Self::Forge]
            .into_iter()
            .find(|source| source.as_str() == text)
    }
}

/// The daemon user's own features from their global Git configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelfIdentity {
    /// `user.email`, normalized.
    pub email: Option<String>,
    /// `user.signingkey`, as a feature: an SSH key (a `key::` literal, a
    /// public key line, or the path of a public key file or of a private
    /// key with its `.pub` beside it) or an OpenPGP fingerprint or key id.
    /// A user id (`Name <email>`) names no key without `gpg`, and is none.
    pub signing_key: Option<SigningKey>,
}

/// The most bytes read of a key file `user.signingkey` names.
const MAX_KEY_FILE: u64 = 64 * 1024;

/// The first line of the file at `path` as an SSH public key, if it is one.
fn public_key_file(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_KEY_FILE).read_to_string(&mut text).ok()?;
    text.lines()
        .find(|line| !line.trim().is_empty())
        .and_then(ssh_fingerprint_of_public_key)
}

/// The feature `user.signingkey` names (as [`SelfIdentity::signing_key`]
/// documents). `value` is what `git config --type=path` printed, so a
/// leading `~/` is already expanded; a relative path is not read (Git would
/// resolve it against whatever directory the signing command runs in).
pub fn signing_key_of_config(value: &str) -> Option<SigningKey> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(fingerprint) = ssh_fingerprint_of_public_key(value) {
        return Some((FeatureKind::SshKey, fingerprint));
    }
    if let Some(key) = normalize_openpgp_key(value) {
        return Some((FeatureKind::OpenpgpKey, key));
    }
    let path = Path::new(value);
    if !path.is_absolute() {
        return None;
    }
    let public = public_key_file(path).or_else(|| {
        let mut with_pub = path.as_os_str().to_owned();
        with_pub.push(".pub");
        public_key_file(&PathBuf::from(with_pub))
    })?;
    Some((FeatureKind::SshKey, public))
}

/// Read the self source: `git config --global --includes --get` of
/// `user.email` and (as a path) `user.signingkey`, with `git_program` in
/// `environment` (the repository state fetcher's: in production the
/// daemon's own, in a test an isolated home), read-only. Only those two keys
/// are read; an unset or unreadable key is none.
pub fn read_self_identity(
    git_program: &Path,
    environment: Option<Arc<Vec<(OsString, OsString)>>>,
) -> SelfIdentity {
    let mut runner = GitRunner::inherited(git_program).without_prompts();
    if let Some(environment) = environment {
        runner = runner.with_base_environment(environment);
    }
    let get = |args: &[&str]| -> Option<String> {
        match runner.text(None, args) {
            Ok(value) => Some(value.trim().to_string()).filter(|value| !value.is_empty()),
            Err(error) => {
                tracing::debug!("vcs activity: {args:?}: {error:#}");
                None
            }
        }
    };
    let email = get(&["config", "--global", "--includes", "--get", "user.email"])
        .map(|email| normalize_email(&email))
        .filter(|email| !email.is_empty());
    let signing_key = get(&[
        "config",
        "--global",
        "--includes",
        "--type=path",
        "--get",
        "user.signingkey",
    ])
    .and_then(|value| signing_key_of_config(&value));
    SelfIdentity { email, signing_key }
}

/// An author of the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAuthor {
    /// The author key (the `author` label).
    pub key: String,
    /// A name for display, never exported.
    pub display_name: Option<String>,
    /// The highest source that declared it.
    pub source: Source,
}

/// A feature of the registry and the author it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryFeature {
    /// Its kind's stored spelling.
    pub kind: String,
    /// Its normalized value.
    pub value: String,
    /// The author it belongs to.
    pub author: String,
    /// The source that assigned it.
    pub source: Source,
    /// Display data (a forge login), never exported.
    pub display: Option<String>,
}

/// A feature a lower source assigned to another author than a higher one
/// did: it goes to the higher source (spec § "The registry").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowedFeature {
    /// The feature's kind.
    pub kind: String,
    /// Its value as the lower source wrote it.
    pub value: String,
    /// The author it belongs to, and the source that decided.
    pub author: String,
    /// That source.
    pub source: Source,
    /// The author the lower source named.
    pub shadowed_author: String,
    /// The lower source.
    pub shadowed_source: Source,
}

/// What a commit's features resolve to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolution {
    /// The author the first owned feature names, and that feature's kind;
    /// `None` when no feature is registered (an unresolved author).
    pub author: Option<(String, FeatureKind)>,
    /// A later feature naming another author, and its kind.
    pub conflict: Option<(String, FeatureKind)>,
}

/// The features one commit carries, normalized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitFeatures {
    /// The parsed signing key, if signed.
    pub signing_key: Option<SigningKey>,
    /// The forge accounts its no-reply addresses name (the email before and
    /// after `.mailmap`).
    pub forge_accounts: Vec<String>,
    /// The email after `.mailmap`, normalized.
    pub email: String,
}

impl CommitFeatures {
    /// The features of a commit whose author email was `raw_email` and is
    /// `mailmapped` after the repository's `.mailmap`.
    pub fn new(raw_email: &str, mailmapped: &str, signing_key: Option<SigningKey>) -> Self {
        let mut forge_accounts = Vec::new();
        for email in [mailmapped, raw_email] {
            if let Some(account) = forge_account_of_email(email) {
                if !forge_accounts.contains(&account.account) {
                    forge_accounts.push(account.account);
                }
            }
        }
        Self {
            signing_key,
            forge_accounts,
            email: normalize_email(mailmapped),
        }
    }

    /// The features in resolution order.
    fn in_order(&self) -> Vec<(FeatureKind, &str)> {
        let mut features: Vec<(FeatureKind, &str)> = Vec::new();
        if let Some((kind, value)) = &self.signing_key {
            features.push((*kind, value));
        }
        features
            .extend(self.forge_accounts.iter().map(|a| (FeatureKind::ForgeAccount, a.as_str())));
        if !self.email.is_empty() {
            features.push((FeatureKind::Email, &self.email));
        }
        features.sort_by_key(|(kind, _)| *kind);
        features
    }
}

/// The registry (module documentation).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    authors: BTreeMap<String, RegistryAuthor>,
    /// By kind and lookup value (an OpenPGP key's key id, else the value).
    features: BTreeMap<(FeatureKind, String), RegistryFeature>,
    shadowed: Vec<ShadowedFeature>,
}

/// The value a feature is looked up by.
fn lookup_value(kind: FeatureKind, value: &str) -> String {
    match kind {
        FeatureKind::OpenpgpKey => openpgp_key_id(value).to_string(),
        _ => value.to_string(),
    }
}

impl Registry {
    /// The registry of the four sources (module documentation): the
    /// configured authors, the self source, and the stored rows (CLI and
    /// forge; a stored row of an unknown kind or source is skipped).
    pub fn build(
        configured: &[ConfiguredAuthor],
        own: &SelfIdentity,
        stored_authors: &[VcsAuthorRecord],
        stored_features: &[VcsAuthorFeatureRecord],
    ) -> Self {
        let mut registry = Self::default();
        for author in configured {
            registry.declare(&author.key, author.display_name.clone(), Source::Config);
            let lists = [
                (FeatureKind::Email, &author.emails),
                (FeatureKind::OpenpgpKey, &author.openpgp_keys),
                (FeatureKind::SshKey, &author.ssh_keys),
                (FeatureKind::ForgeAccount, &author.forge_accounts),
            ];
            for (kind, values) in lists {
                for value in values {
                    registry.assign(kind, value, &author.key, Source::Config, None);
                }
            }
        }
        // Self: the user's own features go to whichever configured author
        // already owns them ("as author key self unless configured
        // otherwise"); the rest to `self`.
        let own_features: Vec<(FeatureKind, String)> = own
            .signing_key
            .iter()
            .cloned()
            .chain(own.email.iter().map(|email| (FeatureKind::Email, email.clone())))
            .collect();
        for (kind, value) in own_features {
            if registry.features.contains_key(&(kind, lookup_value(kind, &value))) {
                continue;
            }
            registry.declare(SELF_AUTHOR, None, Source::SelfIdentity);
            registry.assign(kind, &value, SELF_AUTHOR, Source::SelfIdentity, None);
        }
        let mut stored: Vec<&VcsAuthorRecord> = stored_authors.iter().collect();
        stored.sort_by_key(|author| Source::parse(&author.source));
        for author in stored {
            let Some(source) = Source::parse(&author.source) else {
                continue;
            };
            if is_author_key(&author.author_key) {
                registry.declare(&author.author_key, author.display_name.clone(), source);
            }
        }
        let mut stored: Vec<&VcsAuthorFeatureRecord> = stored_features.iter().collect();
        stored.sort_by_key(|feature| Source::parse(&feature.source));
        for feature in stored {
            let (Some(kind), Some(source)) = (
                FeatureKind::parse(&feature.kind),
                Source::parse(&feature.source),
            ) else {
                continue;
            };
            if !is_author_key(&feature.author_key) {
                continue;
            }
            registry.declare(&feature.author_key, None, source);
            registry.assign(
                kind,
                &feature.value,
                &feature.author_key,
                source,
                feature.display.clone(),
            );
        }
        registry
    }

    /// Declare `key` unless a higher source did (a lower source's display
    /// name fills one the higher source left unset).
    fn declare(&mut self, key: &str, display_name: Option<String>, source: Source) {
        let entry = self.authors.entry(key.to_string()).or_insert_with(|| RegistryAuthor {
            key: key.to_string(),
            display_name: None,
            source,
        });
        if entry.display_name.is_none() {
            entry.display_name = display_name;
        }
    }

    /// Assign a feature, unless a higher (or the same, earlier) source
    /// assigned it: to the same author nothing changes, to another the
    /// assignment is shadowed.
    fn assign(
        &mut self,
        kind: FeatureKind,
        value: &str,
        author: &str,
        source: Source,
        display: Option<String>,
    ) {
        let key = (kind, lookup_value(kind, value));
        match self.features.get(&key) {
            Some(owner) if owner.author != author => self.shadowed.push(ShadowedFeature {
                kind: kind.as_str().to_string(),
                value: value.to_string(),
                author: owner.author.clone(),
                source: owner.source,
                shadowed_author: author.to_string(),
                shadowed_source: source,
            }),
            Some(_) => {}
            None => {
                self.features.insert(
                    key,
                    RegistryFeature {
                        kind: kind.as_str().to_string(),
                        value: value.to_string(),
                        author: author.to_string(),
                        source,
                        display,
                    },
                );
            }
        }
    }

    /// Every author, by key.
    pub fn authors(&self) -> impl Iterator<Item = &RegistryAuthor> {
        self.authors.values()
    }

    /// The author `key`, if registered.
    pub fn author(&self, key: &str) -> Option<&RegistryAuthor> {
        self.authors.get(key)
    }

    /// Every feature, by kind and value.
    pub fn features(&self) -> impl Iterator<Item = &RegistryFeature> {
        self.features.values()
    }

    /// The owner of the feature `(kind, value)` (an OpenPGP key by key id).
    pub fn owner(&self, kind: FeatureKind, value: &str) -> Option<&RegistryFeature> {
        self.features.get(&(kind, lookup_value(kind, value)))
    }

    /// The features a lower source assigned to another author.
    pub fn shadowed(&self) -> &[ShadowedFeature] {
        &self.shadowed
    }

    /// Whether no author is registered (every author is unresolved).
    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }

    /// Resolve a commit's features (module documentation).
    pub fn resolve(&self, features: &CommitFeatures) -> Resolution {
        let mut resolution = Resolution::default();
        for (kind, value) in features.in_order() {
            let Some(owner) = self.owner(kind, value) else {
                continue;
            };
            match &resolution.author {
                None => resolution.author = Some((owner.author.clone(), kind)),
                Some((author, _)) if *author != owner.author && resolution.conflict.is_none() => {
                    resolution.conflict = Some((owner.author.clone(), kind));
                }
                Some(_) => {}
            }
        }
        resolution
    }
}

/// An author key derived from `email`'s local part (spec § "Label value"):
/// lowercased, every character outside `[a-z0-9._-]` replaced by `-`, cut
/// to fit, and given the smallest numeric suffix (`-2`, `-3`, …) that is
/// not in `taken`. `None` when nothing usable remains.
pub fn derive_author_key(email: &str, taken: &BTreeSet<String>) -> Option<String> {
    let email = normalize_email(email);
    let local = email.split('@').next().unwrap_or_default();
    let base: String = local
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let base = base.trim_matches('-').to_string();
    if base.is_empty() {
        return None;
    }
    let fit = |base: &str, suffix: &str| -> String {
        let room = MAX_AUTHOR_KEY_LEN - suffix.len();
        format!("{}{suffix}", &base[..base.len().min(room)])
    };
    let first = fit(&base, "");
    if !taken.contains(&first) {
        return Some(first);
    }
    (2..10_000)
        .map(|n| fit(&base, &format!("-{n}")))
        .find(|candidate| !taken.contains(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FINGERPRINT: &str = "98495F57B1A58A5CEECCCA7379382D0B41C919BA";
    const SSH: &str = "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM";

    fn configured(key: &str, emails: &[&str], openpgp: &[&str]) -> ConfiguredAuthor {
        ConfiguredAuthor {
            key: key.into(),
            emails: emails.iter().map(|e| e.to_string()).collect(),
            openpgp_keys: openpgp.iter().map(|k| k.to_string()).collect(),
            ..ConfiguredAuthor::default()
        }
    }

    fn stored(kind: &str, value: &str, author: &str) -> VcsAuthorFeatureRecord {
        VcsAuthorFeatureRecord {
            kind: kind.into(),
            value: value.into(),
            author_key: author.into(),
            source: "cli".into(),
            observed_at: 0,
            display: None,
        }
    }

    #[test]
    fn sources_rank_config_self_cli_and_the_lower_is_shadowed() {
        let own = SelfIdentity {
            email: Some("me@example.com".into()),
            signing_key: Some((FeatureKind::SshKey, SSH.into())),
        };
        let registry = Registry::build(
            &[configured("zahary", &["me@example.com"], &[])],
            &own,
            &[],
            &[
                stored("email", "me@example.com", "other"),
                stored("email", "bob@example.com", "bob"),
                stored("email", "ghost@example.com", "Bad Key"),
            ],
        );
        // The configured author owns the user's email; the user's SSH key,
        // which no configured author names, is `self`'s.
        assert_eq!(
            registry.owner(FeatureKind::Email, "me@example.com").map(|f| f.author.as_str()),
            Some("zahary")
        );
        let ssh = registry.owner(FeatureKind::SshKey, SSH).expect("the self key");
        assert_eq!(
            (ssh.author.as_str(), ssh.source),
            ("self", Source::SelfIdentity)
        );
        assert_eq!(
            registry.owner(FeatureKind::Email, "bob@example.com").map(|f| f.source),
            Some(Source::Cli)
        );
        assert_eq!(
            registry.owner(FeatureKind::Email, "ghost@example.com"),
            None
        );
        assert_eq!(registry.shadowed().len(), 1);
        let shadowed = &registry.shadowed()[0];
        assert_eq!(
            (shadowed.author.as_str(), shadowed.shadowed_author.as_str()),
            ("zahary", "other")
        );
        let keys: Vec<&str> = registry.authors().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, vec!["bob", "other", "self", "zahary"]);
    }

    #[test]
    fn a_key_decides_before_an_email_and_a_disagreement_is_a_conflict() {
        let registry = Registry::build(
            &[
                configured("zahary", &["z@example.com"], &[FINGERPRINT]),
                configured("bob", &["bob@example.com"], &[]),
            ],
            &SelfIdentity::default(),
            &[],
            &[],
        );
        // A signature carrying only the key id finds the fingerprint.
        let signed = CommitFeatures::new(
            "bob@example.com",
            "bob@example.com",
            Some((FeatureKind::OpenpgpKey, "79382D0B41C919BA".into())),
        );
        let resolution = registry.resolve(&signed);
        assert_eq!(
            resolution.author,
            Some(("zahary".into(), FeatureKind::OpenpgpKey))
        );
        assert_eq!(
            resolution.conflict,
            Some(("bob".into(), FeatureKind::Email))
        );
        let agreeing = CommitFeatures::new("Z@Example.com", "z@example.com", None);
        assert_eq!(
            registry.resolve(&agreeing),
            Resolution {
                author: Some(("zahary".into(), FeatureKind::Email)),
                conflict: None
            }
        );
        let unknown = CommitFeatures::new("nobody@example.com", "nobody@example.com", None);
        assert_eq!(registry.resolve(&unknown), Resolution::default());
    }

    #[test]
    fn a_signing_key_in_git_configuration_names_its_feature() {
        let dir = tempfile::tempdir().expect("tempdir");
        let line =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILyDkHKi1hX0nzjbRRC6zfFvYLD4wGUHRxSK5FZNwfCv x";
        std::fs::write(dir.path().join("id.pub"), format!("{line}\n")).expect("write");
        std::fs::write(
            dir.path().join("id"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\n",
        )
        .expect("write");
        let ssh = Some((FeatureKind::SshKey, SSH.to_string()));
        assert_eq!(signing_key_of_config(line), ssh);
        assert_eq!(signing_key_of_config(&format!("key::{line}")), ssh);
        let public = dir.path().join("id.pub");
        assert_eq!(signing_key_of_config(&public.display().to_string()), ssh);
        // A private key's path: its `.pub` beside it.
        let private = dir.path().join("id");
        assert_eq!(signing_key_of_config(&private.display().to_string()), ssh);
        assert_eq!(
            signing_key_of_config("0x79382D0B41C919BA"),
            Some((FeatureKind::OpenpgpKey, "79382D0B41C919BA".into()))
        );
        assert_eq!(signing_key_of_config("Zahary <z@example.com>"), None);
        assert_eq!(signing_key_of_config("relative/id.pub"), None);
    }

    #[test]
    fn derived_author_keys_take_the_local_part_and_a_suffix_on_collision() {
        let mut taken = BTreeSet::new();
        assert_eq!(
            derive_author_key("Zahary.K+work@example.com", &taken).as_deref(),
            Some("zahary.k-work")
        );
        taken.insert("zahary.k-work".to_string());
        taken.insert("zahary.k-work-2".to_string());
        assert_eq!(
            derive_author_key("zahary.k+work@other.example", &taken).as_deref(),
            Some("zahary.k-work-3")
        );
        let long = format!("{}@example.com", "a".repeat(80));
        let key = derive_author_key(&long, &BTreeSet::new()).expect("a key");
        assert_eq!(key.len(), MAX_AUTHOR_KEY_LEN);
        assert!(is_author_key(&key));
        assert_eq!(derive_author_key("+++@example.com", &BTreeSet::new()), None);
    }
}
