// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry's **CLI source** (`specs/VCS-Activity-Metrics.md` § "The
//! registry", source 3; milestone VAM-M3): what `ah vcs-activity authors
//! add|link|unlink` do to the stored rows, as a library the CLI calls.
//!
//! Every operation checks the request against the registry as a pass would
//! build it ([`Registry::build`] over the configured authors, the self
//! source and the stored rows), so the CLI never stores what the
//! configuration or the self source would override without saying so:
//!
//! * `add` declares an author key (chosen, or derived from the first email
//!   given, [`derive_author_key`]) and links the features given with it. A
//!   key the configuration declares is the configuration's: edit the host
//!   file instead.
//! * `link` links features to a registered author. A feature the
//!   configuration or the self source assigns to another author is
//!   refused (the higher source would win); one stored for another author
//!   moves (a feature belongs to at most one author), and the move is
//!   reported.
//! * `unlink` removes stored features. A feature only the configuration or
//!   the self source assigns is refused, naming where to change it.
//!
//! A change takes effect at the daemon's next pass, which reads the stored
//! rows afresh.

use std::collections::BTreeSet;

use ah_config_types::vcs_activity_metrics::{
    ConfiguredAuthor, is_author_key, normalize_email, normalize_forge_account,
    normalize_openpgp_key, normalize_ssh_fingerprint,
};
use ah_local_db::AnyPool;
use ah_local_db::{VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore};
use anyhow::{Context, Result, bail};

use crate::identity::FeatureKind;
use crate::registry::{Registry, SelfIdentity, Source, derive_author_key};

/// A feature as the CLI names it: its kind and the value as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureArg {
    /// The kind.
    pub kind: FeatureKind,
    /// The value as typed (normalized by [`FeatureArg::normalized`]).
    pub value: String,
}

impl FeatureArg {
    /// The value normalized as the registry compares it, or an error naming
    /// what the value must be (the same rules as the configuration's).
    pub fn normalized(&self) -> Result<String> {
        let (normalized, expected) = match self.kind {
            FeatureKind::Email => (
                Some(normalize_email(&self.value)).filter(|email| !email.is_empty()),
                "an email address",
            ),
            FeatureKind::OpenpgpKey => (
                normalize_openpgp_key(&self.value),
                "an OpenPGP fingerprint (40 or 64 hex digits) or key id (16 hex digits)",
            ),
            FeatureKind::SshKey => (
                normalize_ssh_fingerprint(&self.value),
                "an SSH key fingerprint (SHA256: and 43 base64 characters)",
            ),
            FeatureKind::ForgeAccount => (
                normalize_forge_account(&self.value),
                "a forge account (github:<id>, gitlab:<id> or gitlab:<host>:<id>)",
            ),
        };
        normalized.with_context(|| format!("{:?} is not {expected}", self.value))
    }
}

/// What one feature of an `add` or `link` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    /// Stored for the author.
    Linked {
        /// The kind.
        kind: FeatureKind,
        /// The normalized value.
        value: String,
    },
    /// Stored for the author, taken from the author the CLI had linked it
    /// to before.
    Moved {
        /// The kind.
        kind: FeatureKind,
        /// The normalized value.
        value: String,
        /// The previous author.
        from: String,
    },
    /// Already the author's, through a higher source: nothing stored.
    AlreadyThe {
        /// The kind.
        kind: FeatureKind,
        /// The normalized value.
        value: String,
        /// The source that assigns it.
        source: Source,
    },
}

/// The registry over `pool`'s stored rows (none when the tables do not exist
/// yet: a database no VAM-M3 build migrated).
pub async fn registry(
    pool: &AnyPool,
    configured: &[ConfiguredAuthor],
    own: &SelfIdentity,
) -> Result<Registry> {
    let store = VcsAuthorStore::new(pool);
    let missing = |error: &ah_local_db::VcsActivityStoreError| {
        let text = error.to_string();
        text.contains("no such table") || text.contains("does not exist")
    };
    let authors = match store.authors().await {
        Ok(authors) => authors,
        Err(error) if missing(&error) => Vec::new(),
        Err(error) => return Err(error).context("reading the stored authors"),
    };
    let features = match store.features().await {
        Ok(features) => features,
        Err(error) if missing(&error) => Vec::new(),
        Err(error) => return Err(error).context("reading the stored features"),
    };
    Ok(Registry::build(configured, own, &authors, &features))
}

/// Normalize every feature, refusing the first malformed one.
fn normalized(features: &[FeatureArg]) -> Result<Vec<(FeatureKind, String)>> {
    features
        .iter()
        .map(|feature| Ok((feature.kind, feature.normalized()?)))
        .collect()
}

/// Check that `features` may be stored for `author` (module documentation)
/// and store them; answers what each came to.
async fn link_checked(
    pool: &AnyPool,
    registry: &Registry,
    author: &str,
    features: &[(FeatureKind, String)],
    now: i64,
) -> Result<Vec<LinkOutcome>> {
    for (kind, value) in features {
        if let Some(owner) = registry.owner(*kind, value) {
            if owner.source < Source::Cli && owner.author != author {
                bail!(
                    "{} {value} belongs to author {:?} through {}; {} wins over the CLI, so \
                     change it there",
                    kind.as_str(),
                    owner.author,
                    source_place(owner.source),
                    source_place(owner.source),
                );
            }
        }
    }
    let store = VcsAuthorStore::new(pool);
    let mut outcomes = Vec::new();
    for (kind, value) in features {
        if let Some(owner) = registry.owner(*kind, value) {
            if owner.source < Source::Cli {
                outcomes.push(LinkOutcome::AlreadyThe {
                    kind: *kind,
                    value: value.clone(),
                    source: owner.source,
                });
                continue;
            }
        }
        let previous = store
            .link(&VcsAuthorFeatureRecord {
                kind: kind.as_str().to_string(),
                value: value.clone(),
                author_key: author.to_string(),
                source: Source::Cli.as_str().to_string(),
                observed_at: now,
                display: None,
            })
            .await
            .context("storing the feature")?;
        outcomes.push(match previous {
            Some(from) => LinkOutcome::Moved {
                kind: *kind,
                value: value.clone(),
                from,
            },
            None => LinkOutcome::Linked {
                kind: *kind,
                value: value.clone(),
            },
        });
    }
    Ok(outcomes)
}

/// Where a source is changed, for a message.
pub fn source_place(source: Source) -> &'static str {
    match source {
        Source::Config => "the host configuration ([vcs-activity-metrics.authors])",
        Source::SelfIdentity => "your global Git configuration (user.email, user.signingkey)",
        Source::Cli => "ah vcs-activity authors",
        Source::Forge => "the forge import",
    }
}

/// `ah vcs-activity authors add [KEY] [--display-name] [features…]`: declare
/// an author (module documentation) and link `features` to it; answers the
/// author key and what each feature came to.
pub async fn add(
    pool: &AnyPool,
    configured: &[ConfiguredAuthor],
    own: &SelfIdentity,
    key: Option<&str>,
    display_name: Option<&str>,
    features: &[FeatureArg],
    now: i64,
) -> Result<(String, Vec<LinkOutcome>)> {
    let features = normalized(features)?;
    let registry = registry(pool, configured, own).await?;
    let key = match key {
        Some(key) => {
            if !is_author_key(key) {
                bail!(
                    "{key:?} is not an author key: 1 to 64 characters of a-z, 0-9, '.', '_' \
                     and '-'"
                );
            }
            key.to_string()
        }
        None => {
            let Some((_, email)) = features.iter().find(|(kind, _)| *kind == FeatureKind::Email)
            else {
                bail!("name the author key, or give an --email to derive it from");
            };
            let taken: BTreeSet<String> = registry.authors().map(|a| a.key.clone()).collect();
            derive_author_key(email, &taken)
                .with_context(|| format!("no author key can be derived from {email:?}"))?
        }
    };
    if let Some(existing) = registry.author(&key) {
        if existing.source < Source::Cli {
            bail!(
                "author {key:?} comes from {}; add its features there, or link them with `ah \
                 vcs-activity authors link {key}`",
                source_place(existing.source)
            );
        }
    }
    let display_name = match display_name.map(str::trim) {
        None => None,
        Some(name) if name.is_empty() || name.chars().any(char::is_control) => {
            bail!("the display name must be printable and not empty")
        }
        Some(name) => Some(name.to_string()),
    };
    // Check every feature before storing anything.
    for (kind, value) in &features {
        if let Some(owner) = registry.owner(*kind, value) {
            if owner.source < Source::Cli && owner.author != key {
                bail!(
                    "{} {value} belongs to author {:?} through {}",
                    kind.as_str(),
                    owner.author,
                    source_place(owner.source)
                );
            }
        }
    }
    VcsAuthorStore::new(pool)
        .upsert_author(&VcsAuthorRecord {
            author_key: key.clone(),
            display_name,
            source: Source::Cli.as_str().to_string(),
            created_at: now,
        })
        .await
        .context("storing the author")?;
    let outcomes = link_checked(pool, &registry, &key, &features, now).await?;
    Ok((key, outcomes))
}

/// `ah vcs-activity authors link KEY features…` (module documentation).
pub async fn link(
    pool: &AnyPool,
    configured: &[ConfiguredAuthor],
    own: &SelfIdentity,
    key: &str,
    features: &[FeatureArg],
    now: i64,
) -> Result<Vec<LinkOutcome>> {
    let features = normalized(features)?;
    if features.is_empty() {
        bail!(
            "name at least one feature to link (--email, --ssh-key, --openpgp-key, --forge-account)"
        );
    }
    let registry = registry(pool, configured, own).await?;
    if registry.author(key).is_none() {
        bail!("no author {key:?}; add it first with `ah vcs-activity authors add {key}`");
    }
    link_checked(pool, &registry, key, &features, now).await
}

/// `ah vcs-activity authors unlink features…` (module documentation);
/// answers each feature and the author it was taken from.
pub async fn unlink(
    pool: &AnyPool,
    configured: &[ConfiguredAuthor],
    own: &SelfIdentity,
    features: &[FeatureArg],
) -> Result<Vec<(FeatureKind, String, String)>> {
    let features = normalized(features)?;
    if features.is_empty() {
        bail!("name at least one feature to unlink");
    }
    let registry = registry(pool, configured, own).await?;
    let stored: BTreeSet<(String, String)> = VcsAuthorStore::new(pool)
        .features()
        .await
        .context("reading the stored features")?
        .into_iter()
        .filter(|feature| feature.source == Source::Cli.as_str())
        .map(|feature| (feature.kind, feature.value))
        .collect();
    for (kind, value) in &features {
        if stored.contains(&(kind.as_str().to_string(), value.clone())) {
            continue;
        }
        match registry.owner(*kind, value) {
            Some(owner) => bail!(
                "{} {value} belongs to author {:?} through {}; change it there",
                kind.as_str(),
                owner.author,
                source_place(owner.source)
            ),
            None => bail!("{} {value} is not linked to any author", kind.as_str()),
        }
    }
    let store = VcsAuthorStore::new(pool);
    let mut removed = Vec::new();
    for (kind, value) in features {
        if let Some(author) = store.unlink(kind.as_str(), &value).await? {
            removed.push((kind, value, author));
        }
    }
    Ok(removed)
}
