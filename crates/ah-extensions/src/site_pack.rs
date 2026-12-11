// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Site packs** — the `[[site_packs]]` piece of an Extension
//! (`specs/Extensions.md` § "Site packs", SITE-AREQ1–SITE-AREQ4).
//!
//! A site pack packages what Agent Harbor knows about one web site: the
//! `ah browser` run-scripts that work with it, and a descriptor saying what
//! the site is (`name`, `class`), which hosts the scripts may reach
//! (`domains`), how a login is acquired (`login`), how the site's terms treat
//! agents and therefore its default mode (`terms_posture`, `default_mode`),
//! the fixtures its tests run against (`fixtures`) and its health check
//! (`health_check`). The same format serves bundled, marketplace,
//! organization and workspace packs.
//!
//! This module owns:
//!
//! - the descriptor's typed model and its validation, which every install
//!   path runs (the manifest validator, [`crate::ExtensionManifest::validate`],
//!   calls [`validate_site_packs`]); a missing field is a serde `missing field
//!   `<name>`` error and an empty or malformed one a validation error naming
//!   the field, so an install is refused with the field named;
//! - the pack's **content hash** ([`site_pack_hash`]): the identity a
//!   person's approval is bound to (SITE-AREQ3), over the Extension's name
//!   and version, the pack's descriptor and the bytes of its scripts, so any
//!   changed script or descriptor is a new version that needs approval again;
//! - finding an installed or bundled pack by name and saying where it came
//!   from ([`find_site_pack`], [`SitePackSource`]), which decides whether it
//!   is signed.
//!
//! Running a pack (the trust gate, the approval request and the browser
//! host's domain confinement) is `ah browser run-script --pack`
//! (`crates/ah-cli/src/browser_site_pack.rs`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use agent_browser_profiles::SiteMode;
use agent_browser_profiles::site_modes::normalize_site;
use serde::{Deserialize, Serialize};

use crate::schema::ExtensionError;

/// The most site packs one Extension may declare.
pub const MAX_SITE_PACKS: usize = 64;
/// The most hosts one pack may declare.
pub const MAX_SITE_PACK_DOMAINS: usize = 64;
/// The most scripts one pack may declare.
pub const MAX_SITE_PACK_SCRIPTS: usize = 64;

/// How a login to the site is acquired (SITE-AREQ1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SiteLogin {
    /// The site needs no login.
    None,
    /// A person signs in through an interactive login request
    /// (`specs/Interactive-Login-Requests.md`); the profile keeps the session.
    Interactive,
    /// The pack's scripts use an API key from the vault.
    ApiKey,
}

impl SiteLogin {
    /// The manifest spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            SiteLogin::None => "none",
            SiteLogin::Interactive => "interactive",
            SiteLogin::ApiKey => "api-key",
        }
    }
}

/// How the site's terms treat automated agents (SITE-AREQ4). It sets the
/// site's default mode ([`TermsPosture::implied_mode`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TermsPosture {
    /// The terms allow automated agents: default mode `agent`.
    AllowsAgents,
    /// The terms allow reading but restrict automated writes (messaging,
    /// posting, bidding): default mode `read-only`.
    AllowsReading,
    /// The terms forbid automated agents: default mode `operator-only`, so
    /// agents only read alert mail about the site.
    ForbidsAgents,
}

impl TermsPosture {
    /// The manifest spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            TermsPosture::AllowsAgents => "allows-agents",
            TermsPosture::AllowsReading => "allows-reading",
            TermsPosture::ForbidsAgents => "forbids-agents",
        }
    }

    /// The site mode this posture sets as the default (SITE-AREQ4).
    pub fn implied_mode(self) -> SiteMode {
        match self {
            TermsPosture::AllowsAgents => SiteMode::Agent,
            TermsPosture::AllowsReading => SiteMode::ReadOnly,
            TermsPosture::ForbidsAgents => SiteMode::OperatorOnly,
        }
    }
}

/// How restrictive a mode is: `agent` < `read-only` < `operator-only`.
pub fn mode_rank(mode: SiteMode) -> u8 {
    match mode {
        SiteMode::Agent => 0,
        SiteMode::ReadOnly => 1,
        SiteMode::OperatorOnly => 2,
    }
}

/// One run-script of a pack, run by `ah browser run-script --pack <pack>
/// <name>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePackScript {
    /// The script's name within the pack (lowercase letters, digits, `-`).
    pub name: String,
    /// Extension-relative path of the JavaScript/TypeScript file.
    pub path: String,
    /// One line saying what it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The pack's health check (SITE-AREQ5): which of its scripts checks the
/// site and the page it starts on. The scheduled checks of the real-site
/// suite run it (milestone SP3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePackHealthCheck {
    /// The name of one of the pack's `scripts`.
    pub script: String,
    /// The page the check starts on: an `http`/`https` URL on one of the
    /// pack's declared domains.
    pub url: String,
}

/// A `[[site_packs]]` entry: the descriptor of SITE-AREQ1 plus the pack's
/// scripts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePack {
    /// The pack's name: lowercase letters, digits and `-`, unique within the
    /// Extension. `ah browser run-script --pack` takes it (or
    /// `<extension>/<name>`).
    pub name: String,
    /// Human display name; UIs fall back to `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The site's class, a lowercase slug (for example `dealer-shop`,
    /// `classifieds`, `hosting-console`, `bank-portal`).
    pub class: String,
    /// The hosts the pack's scripts may reach, each covering its subdomains
    /// (the `siteModes` matching rules of
    /// `specs/Agent-Browsers/Agent-Browser-Profiles.md`). At least one. The
    /// browser host refuses every other origin while the pack runs.
    pub domains: Vec<String>,
    /// How a login is acquired.
    pub login: SiteLogin,
    /// How the site's terms treat agents (SITE-AREQ4).
    pub terms_posture: TermsPosture,
    /// Where the terms are, for the person who reviews the pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms_url: Option<String>,
    /// The site's default mode. Absent: the mode `terms_posture` implies. It
    /// may be stricter than that, never looser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<SiteMode>,
    /// Extension-relative files or directories the pack's tests run against.
    /// At least one.
    pub fixtures: Vec<String>,
    /// The pack's health check.
    pub health_check: SitePackHealthCheck,
    /// The pack's run-scripts. At least one.
    pub scripts: Vec<SitePackScript>,
}

impl SitePack {
    /// The site's default mode: the declared one, else the one the terms
    /// posture implies (SITE-AREQ4).
    pub fn effective_default_mode(&self) -> SiteMode {
        self.default_mode.unwrap_or(self.terms_posture.implied_mode())
    }

    /// The declared domains, normalized (lowercase, punycode, no trailing
    /// dot), in declaration order. Validation guarantees they normalize.
    pub fn normalized_domains(&self) -> Vec<String> {
        self.domains
            .iter()
            .filter_map(|raw| normalize_site(raw).ok())
            .map(|host| host.as_str().to_string())
            .collect()
    }

    /// The script named `name`.
    pub fn script(&self, name: &str) -> Option<&SitePackScript> {
        self.scripts.iter().find(|script| script.name == name)
    }
}

fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && value.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Validate an Extension's `[[site_packs]]` beyond what serde enforces (serde
/// already refuses a missing required field, naming it). Every error names
/// the pack and the field.
pub fn validate_site_packs(extension: &str, packs: &[SitePack]) -> Result<(), ExtensionError> {
    if packs.len() > MAX_SITE_PACKS {
        return Err(ExtensionError::Validation(format!(
            "extra '{extension}': at most {MAX_SITE_PACKS} site packs"
        )));
    }
    let mut names = HashSet::new();
    for pack in packs {
        let fail = |field: &str, message: String| {
            Err(ExtensionError::Validation(format!(
                "extra '{extension}': site pack '{}': {field} {message}",
                pack.name
            )))
        };
        if !is_slug(&pack.name) {
            return fail(
                "name",
                "must be lowercase letters, digits or '-' (at most 64)".to_string(),
            );
        }
        if !names.insert(pack.name.as_str()) {
            return fail("name", "is not unique within the extension".to_string());
        }
        if !is_slug(&pack.class) {
            return fail(
                "class",
                "must be a lowercase slug such as 'dealer-shop' or 'bank-portal'".to_string(),
            );
        }
        if pack.domains.is_empty() {
            return fail("domains", "must name at least one host".to_string());
        }
        if pack.domains.len() > MAX_SITE_PACK_DOMAINS {
            return fail(
                "domains",
                format!("may name at most {MAX_SITE_PACK_DOMAINS} hosts"),
            );
        }
        let mut domains = HashSet::new();
        for raw in &pack.domains {
            let host = match normalize_site(raw) {
                Ok(host) => host,
                Err(error) => return fail("domains", format!("entry {error}")),
            };
            if !domains.insert(host.as_str().to_string()) {
                return fail("domains", format!("names '{host}' twice"));
            }
        }
        let implied = pack.terms_posture.implied_mode();
        if let Some(declared) = pack.default_mode {
            if mode_rank(declared) < mode_rank(implied) {
                return fail(
                    "default_mode",
                    format!(
                        "'{declared}' is looser than the '{implied}' that terms_posture '{}' \
                         sets (SITE-AREQ4); declare '{implied}' or a stricter mode",
                        pack.terms_posture.as_str()
                    ),
                );
            }
        }
        if let Some(terms_url) = &pack.terms_url {
            if !is_web_url(terms_url) {
                return fail("terms_url", format!("'{terms_url}' is not an http(s) URL"));
            }
        }
        if pack.fixtures.is_empty() {
            return fail(
                "fixtures",
                "must name at least one file or directory".to_string(),
            );
        }
        for fixture in &pack.fixtures {
            crate::payload::validate_path(fixture).map_err(|error| {
                ExtensionError::Validation(format!(
                    "extra '{extension}': site pack '{}': fixtures entry '{fixture}' must stay \
                     under the extension root: {error}",
                    pack.name
                ))
            })?;
        }
        if pack.scripts.is_empty() {
            return fail("scripts", "must declare at least one script".to_string());
        }
        if pack.scripts.len() > MAX_SITE_PACK_SCRIPTS {
            return fail(
                "scripts",
                format!("may declare at most {MAX_SITE_PACK_SCRIPTS}"),
            );
        }
        let mut script_names = HashSet::new();
        for script in &pack.scripts {
            if !is_slug(&script.name) {
                return fail(
                    "scripts.name",
                    format!(
                        "'{}' must be lowercase letters, digits or '-' (at most 64)",
                        script.name
                    ),
                );
            }
            if !script_names.insert(script.name.as_str()) {
                return fail(
                    "scripts.name",
                    format!("'{}' is not unique within the pack", script.name),
                );
            }
            crate::payload::validate_path(&script.path).map_err(|error| {
                ExtensionError::Validation(format!(
                    "extra '{extension}': site pack '{}': scripts.path '{}' must stay under the \
                     extension root: {error}",
                    pack.name, script.path
                ))
            })?;
        }
        if pack.script(&pack.health_check.script).is_none() {
            return fail(
                "health_check.script",
                format!(
                    "'{}' is not one of the pack's scripts",
                    pack.health_check.script
                ),
            );
        }
        match health_check_host(&pack.health_check.url) {
            Some(host) if covered_by_any(&host, &domains) => {}
            Some(host) => {
                return fail(
                    "health_check.url",
                    format!("is on '{host}', which is not one of the pack's domains"),
                );
            }
            None => {
                return fail(
                    "health_check.url",
                    format!("'{}' is not an http(s) URL", pack.health_check.url),
                );
            }
        }
    }
    Ok(())
}

fn is_web_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// The normalized host of an http(s) URL.
fn health_check_host(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    normalize_site(url.host_str()?).ok().map(|host| host.as_str().to_string())
}

/// Whether `host` is one of `domains` or a subdomain of one (an IP address
/// only matches itself).
pub fn covered_by_any(host: &str, domains: &HashSet<String>) -> bool {
    domains.iter().any(|domain| {
        host == domain
            || (host.len() > domain.len()
                && host.ends_with(domain.as_str())
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
                && !domain.starts_with('[')
                && !domain.chars().all(|c| c.is_ascii_digit() || c == '.'))
    })
}

/// The payload paths a pack declares: its scripts and fixtures. The payload
/// capture (`crate::payload`) reads them as part of the Extension, so they are
/// signed and content-addressed with it.
pub fn declared_paths(pack: &SitePack) -> impl Iterator<Item = &str> {
    pack.scripts
        .iter()
        .map(|script| script.path.as_str())
        .chain(pack.fixtures.iter().map(String::as_str))
}

/// The content hash a person's approval of a pack is bound to (SITE-AREQ3):
/// blake3 over the Extension's name and version, the pack's descriptor (its
/// canonical JSON form, scripts list included) and the bytes of each script,
/// with tagged, length-prefixed framing. Fixtures are test data, not code the
/// browser runs, so they are not part of it; they stay covered by the
/// Extension's own content address and signature.
///
/// `files` are the Extension's captured payload bytes
/// ([`crate::load_extension_payload`]); a script missing from them is an
/// error (the capture reads every declared script, so this means the caller
/// passed bytes of another Extension).
pub fn site_pack_hash(
    extension: &str,
    extension_version: &str,
    pack: &SitePack,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<String, ExtensionError> {
    let descriptor = serde_json::to_vec(pack).map_err(|error| {
        ExtensionError::Validation(format!("site pack '{}' descriptor: {error}", pack.name))
    })?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah.site-pack.v1");
    for part in [
        extension.as_bytes(),
        extension_version.as_bytes(),
        descriptor.as_slice(),
    ] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    let paths: BTreeSet<&str> = pack.scripts.iter().map(|script| script.path.as_str()).collect();
    for path in paths {
        let bytes = files.get(path).ok_or_else(|| {
            ExtensionError::Validation(format!(
                "site pack '{}': script '{path}' is not in the captured payload",
                pack.name
            ))
        })?;
        hasher.update(b"ah.site-pack.script.v1");
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Where a pack came from, which decides whether it is signed (SITE-AREQ3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SitePackSource {
    /// Bundled with Agent Harbor: a built-in Extension of the ah-lib chain
    /// trusted configuration selects. Signed.
    Bundled,
    /// Installed from the Marketplace (or an organization registry) after its
    /// signature verified against a key the configured publisher trust root
    /// trusts — the built-in first-party key, or a key an operator pinned
    /// outside every registry, still pinned now ([`crate::trust_root`]) — and
    /// the bytes on disk are still the ones that verified (the install
    /// record's version identity equals the loaded one). Signed. A key only
    /// the registry offered is never enough: such a pack is [`Self::Unsigned`].
    Marketplace {
        /// The publisher whose key verified the signature.
        publisher: String,
    },
    /// Anything else: a local `--from` install (an organization's or a
    /// workspace's own pack), an Extension placed in the store by hand, a
    /// registry install signed by a key no configured trust root pins (or
    /// pinned no longer), or a marketplace install whose bytes changed since.
    /// Runs in a credentialed profile only after a person approved this exact
    /// version.
    Unsigned,
}

impl SitePackSource {
    /// Whether the pack is signed (bundled, or a verified marketplace
    /// install).
    pub fn is_signed(&self) -> bool {
        !matches!(self, SitePackSource::Unsigned)
    }

    /// A short label for audit records (`bundled`, `marketplace`,
    /// `unsigned`).
    pub fn label(&self) -> &'static str {
        match self {
            SitePackSource::Bundled => "bundled",
            SitePackSource::Marketplace { .. } => "marketplace",
            SitePackSource::Unsigned => "unsigned",
        }
    }
}

/// A pack found by [`find_site_pack`], with the bytes it runs.
#[derive(Clone, Debug)]
pub struct ResolvedSitePack {
    /// The Extension that declares it.
    pub extension: String,
    /// The Extension's version.
    pub extension_version: String,
    /// The Extension's version identity (`name@version+blake3:<hash>`).
    pub extension_identity: String,
    /// The Extension's directory.
    pub dir: PathBuf,
    /// The pack.
    pub pack: SitePack,
    /// The pack's content hash ([`site_pack_hash`]).
    pub hash: String,
    /// Where it came from.
    pub source: SitePackSource,
    /// The captured payload bytes, keyed by Extension-relative path: a script
    /// runs from these bytes, the ones [`Self::hash`] covers, never from a
    /// second read of the file.
    files: BTreeMap<String, Vec<u8>>,
}

impl ResolvedSitePack {
    /// `<extension>/<pack>`, the fully qualified name.
    pub fn qualified_name(&self) -> String {
        format!("{}/{}", self.extension, self.pack.name)
    }

    /// The text of the script named `name`, from the captured bytes.
    pub fn script_text(&self, name: &str) -> Result<String, ExtensionError> {
        let script = self.pack.script(name).ok_or_else(|| {
            ExtensionError::Validation(format!(
                "site pack '{}' has no script '{name}' (it has: {})",
                self.qualified_name(),
                self.pack
                    .scripts
                    .iter()
                    .map(|script| script.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        let bytes = self.files.get(&script.path).ok_or_else(|| {
            ExtensionError::Validation(format!(
                "site pack '{}': script '{}' is not in the captured payload",
                self.qualified_name(),
                script.path
            ))
        })?;
        String::from_utf8(bytes.clone()).map_err(|_| {
            ExtensionError::Validation(format!(
                "site pack '{}': script '{}' is not UTF-8 text",
                self.qualified_name(),
                script.path
            ))
        })
    }
}

/// Load the Extension at `dir`, find its pack `pack`, hash it and classify
/// where it came from. `builtin` says the directory is a built-in's.
pub fn load_site_pack(
    dir: &std::path::Path,
    pack: &str,
    builtin: bool,
) -> Result<ResolvedSitePack, ExtensionError> {
    let (extension, files) = crate::load_extension_payload(dir)?;
    let manifest = &extension.manifest;
    let found = manifest
        .site_packs
        .iter()
        .find(|candidate| candidate.name == pack)
        .cloned()
        .ok_or_else(|| {
            ExtensionError::Validation(format!(
                "extension '{}' declares no site pack '{pack}'",
                manifest.name
            ))
        })?;
    let hash = site_pack_hash(&manifest.name, &manifest.version, &found, &files)?;
    let identity = extension.version_identity().to_string();
    let source = if builtin {
        SitePackSource::Bundled
    } else {
        // Signed means signed, over exactly these bytes, by a key the
        // configured trust root trusts NOW (SITE-AREQ3). The install record
        // is a file in the store, so it is believed only when its recorded
        // publication signature verifies under the root's key for the
        // recorded account over the identity captured from this tree
        // (#633-a): a store writer can rewrite the record and the tree, not
        // the signature. The root is read afresh, so un-pinning a publisher
        // stops its packs running unapproved, and a root that cannot be read
        // trusts nothing (fail closed to the approval path).
        let captured = extension.version_identity();
        let trust_root = crate::trust_root::TrustRoot::discover();
        match crate::provenance::ExtensionProvenance::load_from_store_dir(dir) {
            Some(provenance)
                if trust_root.as_ref().is_ok_and(|root| {
                    provenance
                        .verified_trust(&captured, root)
                        .is_some_and(|trust| trust.is_trusted())
                }) =>
            {
                SitePackSource::Marketplace {
                    publisher: provenance.publisher_id.unwrap_or_default(),
                }
            }
            _ => SitePackSource::Unsigned,
        }
    };
    Ok(ResolvedSitePack {
        extension: manifest.name.clone(),
        extension_version: manifest.version.clone(),
        extension_identity: identity,
        dir: dir.to_path_buf(),
        pack: found,
        hash,
        source,
        files,
    })
}

/// Find the pack `reference` names — `<pack>` or `<extension>/<pack>` — among
/// the installed Extensions and, beneath them, the built-ins
/// (`store`). An unqualified name that two Extensions declare is refused,
/// naming both, rather than guessed.
pub fn find_site_pack(
    store: &crate::builtin::InstalledWithBuiltins,
    reference: &str,
) -> Result<ResolvedSitePack, ExtensionError> {
    let (extension, pack) = match reference.split_once('/') {
        Some((extension, pack)) => (Some(extension), pack),
        None => (None, reference),
    };
    if !is_slug(pack) || extension.is_some_and(|name| name.is_empty() || name.contains('/')) {
        return Err(ExtensionError::InvalidReference(reference.to_string()));
    }
    let layered = store.layered();
    let candidates: Vec<String> = match extension {
        Some(name) => vec![name.to_string()],
        None => crate::store::ExtensionStore::extension_names(&layered),
    };
    let mut matches = Vec::new();
    for name in candidates {
        let resolved = match layered.resolve(&name) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => continue,
            Err(error) if extension.is_some() => {
                return Err(ExtensionError::Validation(format!("{error:#}")));
            }
            // An unrelated broken Extension does not hide every pack.
            Err(_) => continue,
        };
        let (manifest, source) = resolved;
        if manifest.site_packs.iter().any(|candidate| candidate.name == pack) {
            matches.push((name, source));
        }
    }
    let (name, source) = match matches.len() {
        0 => {
            return Err(ExtensionError::Validation(format!(
                "no installed or bundled extension declares site pack '{reference}'"
            )));
        }
        1 => matches.remove(0),
        _ => {
            return Err(ExtensionError::Validation(format!(
                "site pack '{pack}' is declared by several extensions ({}); name one as \
                 <extension>/{pack}",
                matches.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(", ")
            )));
        }
    };
    let (dir, builtin) = match source {
        crate::builtin::ExtensionSource::Installed(dir) => (dir, false),
        crate::builtin::ExtensionSource::Builtin(_) => {
            let dir = store
                .builtins()
                .materialized_dir(&name)
                .map_err(|error| ExtensionError::Validation(format!("{error:#}")))?
                .ok_or_else(|| {
                    ExtensionError::Validation(format!(
                        "built-in extension '{name}' is unavailable"
                    ))
                })?;
            (dir, true)
        }
    };
    load_site_pack(&dir, pack, builtin)
}

/// Every site pack of the **installed** Extensions, each loaded as
/// [`find_site_pack`] loads one, in Extension and declaration order. A
/// built-in's packs are not listed; [`checked_site_packs`] adds those a
/// person enabled.
pub fn installed_site_packs(
    store: &crate::builtin::InstalledWithBuiltins,
) -> Vec<(String, Result<ResolvedSitePack, ExtensionError>)> {
    checked_site_packs(store, &std::collections::BTreeSet::new())
}

/// The site packs whose health checks the real-site suite runs (SITE-AREQ5,
/// `ah browser real-sites`), each loaded as [`find_site_pack`] loads one, in
/// Extension and declaration order: every pack of the installed Extensions,
/// and the packs of the **bundled** Extensions named in `enabled` (the
/// Extensions the configuration makes effective). A bundled pack is
/// disabled until a person enables its Extension (SITE-AREQ2), so a built-in
/// not in `enabled` contributes nothing. An installed Extension shadows a
/// built-in of the same name, as everywhere else.
///
/// A pack that does not load (its Extension's payload changed on disk into an
/// invalid one, say) is listed as `<extension>/<pack>` with its error, so the
/// suite can report it rather than silently drop it; an Extension whose
/// manifest does not parse declares nothing anyone can read and is skipped.
pub fn checked_site_packs(
    store: &crate::builtin::InstalledWithBuiltins,
    enabled: &std::collections::BTreeSet<String>,
) -> Vec<(String, Result<ResolvedSitePack, ExtensionError>)> {
    let layered = store.layered();
    let mut packs = Vec::new();
    for name in crate::store::ExtensionStore::extension_names(&layered) {
        let Ok(Some((manifest, source))) = layered.resolve(&name) else {
            continue;
        };
        let (dir, builtin) = match source {
            crate::builtin::ExtensionSource::Installed(dir) => (dir, false),
            crate::builtin::ExtensionSource::Builtin(_) => {
                if manifest.site_packs.is_empty() || !enabled.contains(&name) {
                    continue;
                }
                match store.builtins().materialized_dir(&name) {
                    Ok(Some(dir)) => (dir, true),
                    Ok(None) => continue,
                    Err(error) => {
                        for pack in &manifest.site_packs {
                            packs.push((
                                format!("{name}/{}", pack.name),
                                Err(ExtensionError::Validation(format!("{error:#}"))),
                            ));
                        }
                        continue;
                    }
                }
            }
        };
        for pack in &manifest.site_packs {
            let qualified = format!("{name}/{}", pack.name);
            packs.push((qualified, load_site_pack(&dir, &pack.name, builtin)));
        }
    }
    packs
}

/// The bundled Extensions that declare site packs, with the packs' names, in
/// name order: what a fresh install offers before anyone enables one
/// (SITE-AREQ2). An installed Extension of the same name shadows a built-in
/// and is not listed.
pub fn bundled_site_pack_extensions(
    store: &crate::builtin::InstalledWithBuiltins,
) -> Vec<(String, Vec<String>)> {
    let layered = store.layered();
    let mut bundled = Vec::new();
    for entry in store.builtins().entries() {
        let Ok(Some((manifest, crate::builtin::ExtensionSource::Builtin(_)))) =
            layered.resolve(&entry.name)
        else {
            continue;
        };
        if manifest.site_packs.is_empty() {
            continue;
        }
        bundled.push((
            entry.name.clone(),
            manifest.site_packs.iter().map(|pack| pack.name.clone()).collect(),
        ));
    }
    bundled.sort();
    bundled
}

/// The basename of the site-pack audit log, in the Extensions store root.
pub const SITE_PACK_AUDIT_LOG: &str = "site-pack-audit.jsonl";

/// One line of the site-pack audit log
/// (`<Extensions store>/site-pack-audit.jsonl`): every run-gate decision and
/// refused host (`ah browser run-script --pack`), and every promotion to the
/// organization's set and publication outward, allowed or refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePackAuditRecord {
    /// RFC 3339.
    pub timestamp: String,
    /// `run_allowed`, `run_refused`, `domain_refused`, `promoted`,
    /// `promotion_refused`, `published` or `publication_refused`.
    pub event: String,
    /// `<extension>/<pack>`.
    pub pack: String,
    /// The pack's content hash, when the pack loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_hash: Option<String>,
    /// The script, when one was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// The browser profile of a run (empty for a promotion or publication).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// Who asked: the agent session, or the person at the terminal.
    pub requested_by: String,
    /// Why (the trust basis of an allowed run, the refusal's code, the
    /// refused URL, the set or target written).
    pub detail: String,
    /// The approval request involved, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request: Option<String>,
}

/// The site-pack audit log's path.
pub fn site_pack_audit_log_path() -> PathBuf {
    crate::extensions_store_root().join(SITE_PACK_AUDIT_LOG)
}

/// Append `record` to the site-pack audit log and the `ah_audit` tracing
/// target. A failure to persist is reported through tracing and never changes
/// the outcome of what is audited.
pub fn append_site_pack_audit(record: &SitePackAuditRecord) {
    tracing::warn!(
        target: "ah_audit",
        event = %record.event,
        pack = %record.pack,
        profile = %record.profile,
        requested_by = %record.requested_by,
        detail = %record.detail,
        "site pack"
    );
    let path = site_pack_audit_log_path();
    let result = (|| -> anyhow::Result<()> {
        use anyhow::Context as _;
        use std::io::Write as _;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let line = serde_json::to_string(record)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        writeln!(file, "{line}").with_context(|| format!("appending to {}", path.display()))?;
        Ok(())
    })();
    if let Err(error) = result {
        tracing::warn!(%error, "could not write the site-pack audit record");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack() -> SitePack {
        SitePack {
            name: "shop".into(),
            title: None,
            class: "dealer-shop".into(),
            domains: vec!["Shop.Example.".into()],
            login: SiteLogin::None,
            terms_posture: TermsPosture::AllowsReading,
            terms_url: None,
            default_mode: None,
            fixtures: vec!["fixtures".into()],
            health_check: SitePackHealthCheck {
                script: "search".into(),
                url: "https://www.shop.example/".into(),
            },
            scripts: vec![SitePackScript {
                name: "search".into(),
                path: "scripts/search.js".into(),
                description: None,
            }],
        }
    }

    fn files(script: &str) -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([("scripts/search.js".to_string(), script.as_bytes().to_vec())])
    }

    #[test]
    fn a_valid_pack_normalizes_its_domains_and_derives_its_default_mode() {
        validate_site_packs("ext", &[pack()]).expect("valid");
        assert_eq!(
            pack().normalized_domains(),
            vec!["shop.example".to_string()]
        );
        assert_eq!(pack().effective_default_mode(), SiteMode::ReadOnly);
    }

    #[test]
    fn a_default_mode_looser_than_the_terms_posture_is_refused() {
        let mut loose = pack();
        loose.terms_posture = TermsPosture::ForbidsAgents;
        loose.default_mode = Some(SiteMode::ReadOnly);
        let error = validate_site_packs("ext", &[loose]).unwrap_err().to_string();
        assert!(error.contains("default_mode"), "{error}");
        let mut strict = pack();
        strict.default_mode = Some(SiteMode::OperatorOnly);
        validate_site_packs("ext", &[strict]).expect("stricter is fine");
    }

    #[test]
    fn each_malformed_field_is_named() {
        type Mutation = Box<dyn Fn(&mut SitePack)>;
        let cases: Vec<(&str, Mutation)> = vec![
            ("domains", Box::new(|p| p.domains.clear())),
            (
                "domains",
                Box::new(|p| p.domains = vec!["https://shop.example/".into()]),
            ),
            ("fixtures", Box::new(|p| p.fixtures.clear())),
            ("scripts", Box::new(|p| p.scripts.clear())),
            ("class", Box::new(|p| p.class = "Dealer Shop".into())),
            (
                "health_check.script",
                Box::new(|p| p.health_check.script = "nope".into()),
            ),
            (
                "health_check.url",
                Box::new(|p| p.health_check.url = "https://elsewhere.example/".into()),
            ),
            (
                "health_check.url",
                Box::new(|p| p.health_check.url = "ftp://shop.example/".into()),
            ),
            (
                "scripts.path",
                Box::new(|p| p.scripts[0].path = "../escape.js".into()),
            ),
        ];
        for (field, mutate) in cases {
            let mut bad = pack();
            mutate(&mut bad);
            let error = validate_site_packs("ext", &[bad]).unwrap_err().to_string();
            assert!(error.contains(field), "expected '{field}' in: {error}");
        }
    }

    #[test]
    fn the_hash_changes_with_a_script_the_descriptor_or_the_version() {
        let base = site_pack_hash("ext", "1.0.0", &pack(), &files("a")).unwrap();
        assert_eq!(
            base,
            site_pack_hash("ext", "1.0.0", &pack(), &files("a")).unwrap()
        );
        assert_ne!(
            base,
            site_pack_hash("ext", "1.0.0", &pack(), &files("b")).unwrap()
        );
        assert_ne!(
            base,
            site_pack_hash("ext", "1.0.1", &pack(), &files("a")).unwrap()
        );
        let mut wider = pack();
        wider.domains.push("cdn.example".into());
        assert_ne!(
            base,
            site_pack_hash("ext", "1.0.0", &wider, &files("a")).unwrap()
        );
        assert!(site_pack_hash("ext", "1.0.0", &pack(), &BTreeMap::new()).is_err());
    }

    #[test]
    fn coverage_follows_label_boundaries() {
        let domains: HashSet<String> = ["shop.example".to_string(), "127.0.0.1".to_string()].into();
        assert!(covered_by_any("shop.example", &domains));
        assert!(covered_by_any("www.shop.example", &domains));
        assert!(!covered_by_any("evilshop.example", &domains));
        assert!(!covered_by_any("example", &domains));
        assert!(covered_by_any("127.0.0.1", &domains));
        assert!(!covered_by_any("1.127.0.0.1", &domains));
    }
}
