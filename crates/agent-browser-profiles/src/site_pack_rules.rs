// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The site-mode rules a site pack's enablement writes into a profile
//! (SITE-AREQ4 in `specs/Extensions.md`; milestone SP4 of
//! `milestones/2026-11-17-Site-Packs.milestones.org`).
//!
//! A pack declares how its site's terms treat agents, and that sets the
//! site's default mode. When a person enables the pack, every Agent Browser
//! Profile gets one `siteModes.sites[]` rule per declared domain that no rule
//! of the profile already covers, carrying the pack as its `source` (the
//! "stated reason"); a profile created later gets the rules of every enabled
//! pack. Disabling the pack removes exactly the rules carrying its source.
//!
//! The rules never loosen a profile and never touch the operator's:
//!
//! - a domain an existing rule covers (the operator's, or another pack's) is
//!   left to that rule, because the operator's explicit modes hold;
//! - a written rule has the stricter of the profile's default mode and the
//!   pack's default mode, so a pack whose terms allow agents cannot open a
//!   site a profile restricts by default.
//!
//! Profiles are edited as raw JSON: every other key of `metadata.json` (and
//! of the `siteModes` block) is kept as it was, the result is validated by
//! [`SitePolicy::from_config`] before it is written, and the file is replaced
//! atomically (a temporary file in the same directory, then `rename(2)`), so
//! a reader never sees half a file and a malformed result is never written.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::site_modes::{SITE_MODES_KEY, SiteHost, SiteMode, SiteModesError, SitePolicy};

/// The rules one pack asks for: its `source`
/// (`crate::site_modes::site_pack_rule_source`), its normalized domains and
/// its declared default mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRules {
    /// `site-pack:<extension>/<pack>`.
    pub source: String,
    /// The pack's declared domains, normalized.
    pub domains: Vec<SiteHost>,
    /// The pack's default mode (SITE-AREQ4).
    pub mode: SiteMode,
}

/// What writing a pack's rules did to one profile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackRulesWritten {
    /// The domains a rule was added for, with the mode written.
    pub added: Vec<(String, SiteMode)>,
    /// The domains left alone because a rule already covers them, with that
    /// rule's site.
    pub covered: Vec<(String, String)>,
}

/// The directories of the profiles under `base_dir` (each directory holding a
/// `metadata.json`), name-sorted. A missing base directory has none.
pub fn profile_dirs(base_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(base_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.path().join(crate::METADATA_FILE_NAME).is_file() {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// Add `pack`'s rules to the profile at `profile_dir` (module docs). Writing
/// the same pack twice adds nothing the second time.
pub fn write_pack_rules(
    profile_dir: &Path,
    pack: &PackRules,
) -> Result<PackRulesWritten, SiteModesError> {
    let (path, mut metadata) = read_metadata(profile_dir)?;
    let policy = SitePolicy::from_config(metadata.get(SITE_MODES_KEY)).map_err(|error| {
        SiteModesError::new(format!(
            "{} has an invalid {SITE_MODES_KEY} block: {error}",
            path.display()
        ))
    })?;
    let mode = stricter(policy.default_mode(), pack.mode);
    let mut written = PackRulesWritten::default();
    let mut new_entries = Vec::new();
    for domain in &pack.domains {
        if let Some(rule) = policy.mode_for_site_host(domain).rule {
            written
                .covered
                .push((domain.as_str().to_string(), rule.site.as_str().to_string()));
            continue;
        }
        // A domain an earlier domain of the same pack covers gets no second
        // rule either (`shop.example` then `www.shop.example`).
        if new_entries.iter().any(|(site, _): &(SiteHost, SiteMode)| site.covers(domain)) {
            continue;
        }
        new_entries.push((domain.clone(), mode));
        written.added.push((domain.as_str().to_string(), mode));
    }
    if new_entries.is_empty() {
        return Ok(written);
    }
    let block = site_modes_object(&mut metadata, &path)?;
    let sites = block.entry("sites").or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(sites) = sites else {
        return Err(SiteModesError::new(format!(
            "{}: {SITE_MODES_KEY}.sites must be an array",
            path.display()
        )));
    };
    for (site, mode) in new_entries {
        sites.push(json!({ "site": site.as_str(), "mode": mode.as_str(), "source": pack.source }));
    }
    write_metadata(&path, metadata)?;
    Ok(written)
}

/// Remove every rule whose `source` is `source` from the profile at
/// `profile_dir`; the operator's rules and other packs' stay. Returns the
/// sites of the removed rules.
pub fn remove_pack_rules(profile_dir: &Path, source: &str) -> Result<Vec<String>, SiteModesError> {
    let (path, mut metadata) = read_metadata(profile_dir)?;
    let Some(Value::Object(block)) = metadata.get_mut(SITE_MODES_KEY) else {
        return Ok(Vec::new());
    };
    let Some(Value::Array(sites)) = block.get_mut("sites") else {
        return Ok(Vec::new());
    };
    let mut removed = Vec::new();
    sites.retain(|entry| {
        let ours = entry.get("source").and_then(Value::as_str) == Some(source);
        if ours {
            removed.push(entry.get("site").and_then(Value::as_str).unwrap_or_default().to_string());
        }
        !ours
    });
    if removed.is_empty() {
        return Ok(removed);
    }
    write_metadata(&path, metadata)?;
    Ok(removed)
}

/// The stricter of two modes (`agent` < `read-only` < `operator-only`).
pub fn stricter(a: SiteMode, b: SiteMode) -> SiteMode {
    let rank = |mode: SiteMode| match mode {
        SiteMode::Agent => 0,
        SiteMode::ReadOnly => 1,
        SiteMode::OperatorOnly => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

fn read_metadata(profile_dir: &Path) -> Result<(PathBuf, Map<String, Value>), SiteModesError> {
    let path = profile_dir.join(crate::METADATA_FILE_NAME);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        SiteModesError::new(format!("{} cannot be read: {error}", path.display()))
    })?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(metadata)) => Ok((path, metadata)),
        Ok(_) => Err(SiteModesError::new(format!(
            "{} is not a JSON object",
            path.display()
        ))),
        Err(error) => Err(SiteModesError::new(format!(
            "{} is not valid JSON: {error}",
            path.display()
        ))),
    }
}

/// The profile's `siteModes` object, created empty when absent.
fn site_modes_object<'a>(
    metadata: &'a mut Map<String, Value>,
    path: &Path,
) -> Result<&'a mut Map<String, Value>, SiteModesError> {
    let block = metadata.entry(SITE_MODES_KEY).or_insert_with(|| Value::Object(Map::new()));
    match block {
        Value::Object(block) => Ok(block),
        _ => Err(SiteModesError::new(format!(
            "{}: {SITE_MODES_KEY} must be an object",
            path.display()
        ))),
    }
}

/// Validate the edited block, then replace the file atomically.
fn write_metadata(path: &Path, metadata: Map<String, Value>) -> Result<(), SiteModesError> {
    SitePolicy::from_config(metadata.get(SITE_MODES_KEY)).map_err(|error| {
        SiteModesError::new(format!(
            "the edited {SITE_MODES_KEY} block of {} would be invalid: {error}",
            path.display()
        ))
    })?;
    let text = serde_json::to_string_pretty(&Value::Object(metadata))
        .map_err(|error| SiteModesError::new(format!("{}: {error}", path.display())))?;
    let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&temp, text.as_bytes())
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            SiteModesError::new(format!("{} cannot be written: {error}", path.display()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_modes::{normalize_site, site_pack_rule_source};

    fn profile(dir: &Path, site_modes: Option<Value>) {
        let mut metadata = json!({
            "schemaVersion": 2,
            "profileName": "shopper",
            "createdAt": "2026-11-26T00:00:00Z",
            "updatedAt": "2026-11-26T00:00:00Z",
            "createdBy": ["test"],
            "loginExpectations": [],
            "unrelated": { "kept": true }
        });
        if let Some(site_modes) = site_modes {
            metadata[SITE_MODES_KEY] = site_modes;
        }
        std::fs::write(dir.join("metadata.json"), metadata.to_string()).unwrap();
    }

    fn metadata(dir: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("metadata.json")).unwrap()).unwrap()
    }

    fn pack(mode: SiteMode, domains: &[&str]) -> PackRules {
        PackRules {
            source: site_pack_rule_source("auction-tools", "auction"),
            domains: domains.iter().map(|d| normalize_site(d).unwrap()).collect(),
            mode,
        }
    }

    #[test]
    fn rules_are_added_for_uncovered_domains_only_and_removed_by_source() {
        let dir = tempfile::tempdir().unwrap();
        profile(
            dir.path(),
            Some(json!({ "sites": [{ "site": "shop.example", "mode": "agent" }] })),
        );
        let pack = pack(
            SiteMode::OperatorOnly,
            &["auction.example", "www.auction.example", "cdn.shop.example"],
        );
        let written = write_pack_rules(dir.path(), &pack).unwrap();
        assert_eq!(
            written.added,
            vec![("auction.example".to_string(), SiteMode::OperatorOnly)],
            "one rule, for the domain nothing covers; its subdomain is covered by it"
        );
        assert_eq!(
            written.covered,
            vec![("cdn.shop.example".to_string(), "shop.example".to_string())],
            "the operator's rule for the parent domain holds"
        );
        let after = metadata(dir.path());
        assert_eq!(
            after["unrelated"],
            json!({ "kept": true }),
            "other keys survive"
        );
        assert_eq!(
            after[SITE_MODES_KEY]["sites"],
            json!([
                { "site": "shop.example", "mode": "agent" },
                { "site": "auction.example", "mode": "operator-only",
                  "source": "site-pack:auction-tools/auction" }
            ])
        );
        assert_eq!(
            write_pack_rules(dir.path(), &pack).unwrap().added,
            vec![],
            "idempotent"
        );

        let removed = remove_pack_rules(dir.path(), &pack.source).unwrap();
        assert_eq!(removed, vec!["auction.example".to_string()]);
        assert_eq!(
            metadata(dir.path())[SITE_MODES_KEY]["sites"],
            json!([{ "site": "shop.example", "mode": "agent" }]),
            "the operator's rule stays"
        );
    }

    #[test]
    fn a_written_rule_never_loosens_the_profiles_default() {
        let dir = tempfile::tempdir().unwrap();
        profile(dir.path(), Some(json!({ "default": "read-only" })));
        let written =
            write_pack_rules(dir.path(), &pack(SiteMode::Agent, &["auction.example"])).unwrap();
        assert_eq!(
            written.added,
            vec![("auction.example".to_string(), SiteMode::ReadOnly)]
        );
    }

    #[test]
    fn a_profile_without_site_modes_gets_a_block_and_a_malformed_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        profile(dir.path(), None);
        write_pack_rules(
            dir.path(),
            &pack(SiteMode::OperatorOnly, &["auction.example"]),
        )
        .unwrap();
        let policy = crate::site_modes::load_profile_site_policy(dir.path()).unwrap();
        assert_eq!(policy.rules().len(), 1);
        assert_eq!(
            policy.rules()[0].source.as_deref(),
            Some("site-pack:auction-tools/auction")
        );

        let broken = tempfile::tempdir().unwrap();
        profile(broken.path(), Some(json!({ "sites": "nope" })));
        let before = std::fs::read(broken.path().join("metadata.json")).unwrap();
        assert!(
            write_pack_rules(broken.path(), &pack(SiteMode::OperatorOnly, &["a.example"])).is_err()
        );
        assert_eq!(
            std::fs::read(broken.path().join("metadata.json")).unwrap(),
            before,
            "a malformed block is left as it was"
        );
    }

    #[test]
    fn profile_dirs_lists_only_directories_with_metadata() {
        let base = tempfile::tempdir().unwrap();
        for name in ["b", "a"] {
            std::fs::create_dir(base.path().join(name)).unwrap();
            profile(&base.path().join(name), None);
        }
        std::fs::create_dir(base.path().join("no-metadata")).unwrap();
        let dirs = profile_dirs(base.path()).unwrap();
        assert_eq!(dirs, vec![base.path().join("a"), base.path().join("b")]);
        assert_eq!(
            profile_dirs(&base.path().join("missing")).unwrap(),
            Vec::<PathBuf>::new()
        );
    }
}
