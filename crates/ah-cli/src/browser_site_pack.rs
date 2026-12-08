// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running a site pack's script: `ah browser run-script --pack <pack>
//! <script>` (`specs/Extensions.md` § "Site packs", SITE-AREQ1 and
//! SITE-AREQ3; `specs/Browser-Automation/Browser-Command.md` § "Site packs").
//!
//! A pack's scripts are trusted code: they run in a browser profile that
//! holds the site's login, while the reasoning agent only receives what they
//! produce. So before anything is launched, [`gate`]:
//!
//! 1. finds the pack among the installed and bundled Extensions and loads it
//!    through the payload capture, which validates the descriptor and hashes
//!    the exact bytes that will run (`ah_extensions::site_pack`);
//! 2. lets it run when it is **signed**: bundled with Agent Harbor (and its
//!    Extension enabled by a person: a bundled pack is disabled until then,
//!    `SITE_PACK_DISABLED`), or installed from the Marketplace with its
//!    signature verified and its bytes unchanged since;
//! 3. otherwise lets it run only when a person approved **this exact
//!    version** (its content hash) through an approval request in the daemon's
//!    database (`ah_rest_server::handlers::site_pack_approvals`). Without one
//!    it raises the request, so the person finds it in the inbox, and
//!    refuses the run (`SITE_PACK_UNAPPROVED`). A changed script or
//!    descriptor is a new hash and needs a new approval.
//!
//! Every Agent Browser Profile is treated as credentialed: profiles exist to
//! keep a site's login, and Agent Harbor cannot tell from outside which
//! cookies a profile holds, so the gate applies to every profile.
//!
//! The run itself carries the pack's scope (`options.sitePack`): the
//! Electron automation host confines every request, navigation, `goto` and
//! `fetch` of the run to the pack's declared domains, in the same choke point
//! that enforces the profile's site modes. A refusal of a host outside them
//! is a `site_mode_refused` event with `reason: "outside-pack-domains"`;
//! [`audit_run`] records each one, and every gate decision, in the site-pack
//! audit log (`<extensions store>/site-pack-audit.jsonl`) and under the
//! `ah_audit` tracing target.
//!
//! The gate runs outside every agent sandbox: in a person's `ah browser` at
//! the terminal, or, for an agent session, in the daemon's browser host
//! (`ah browser internal-run`), which loads the pack from the daemon's own
//! store: the session only names the pack and the script.

use ah_extensions::site_pack::{ResolvedSitePack, find_site_pack};
use anyhow::{Context as _, Result, anyhow};
use chrono::Utc;
use serde_json::{Value, json};

/// The error code of a run refused because the pack's version is neither
/// signed nor approved by a person.
pub(crate) const SITE_PACK_UNAPPROVED: &str = "SITE_PACK_UNAPPROVED";
/// The error code of a pack that cannot be found or loaded.
pub(crate) const SITE_PACK_INVALID: &str = "SITE_PACK_INVALID";
/// The error code of a bundled pack whose Extension no person has enabled
/// (SITE-AREQ2: bundled packs are disabled until a person enables them).
pub(crate) const SITE_PACK_DISABLED: &str = "SITE_PACK_DISABLED";

/// What a site-pack decision reads from the configuration: the Extension
/// store, whose built-ins come from the ah-lib chain **trusted**
/// configuration selects (`crate::extensions_resolve::resolution_store`), and the
/// Extensions the configuration makes effective, the set `ah extensions
/// list` reports as enabled (`configured_effective_names`). A bundled pack
/// runs, and is health-checked, only while its Extension is in `enabled`.
pub(crate) struct PackContext {
    pub store: ah_extensions::builtin::InstalledWithBuiltins,
    pub enabled: std::collections::BTreeSet<String>,
    /// Why the configuration could not be read, when it could not: then no
    /// bundled pack counts as enabled (fail closed) and its refusal says why.
    pub config_error: Option<String>,
}

/// The [`PackContext`] of this process. The daemon's browser host, which runs
/// an agent session's pack, reads the host's own configuration (the
/// directory it was started in decides nothing,
/// `crate::config::load_host_config`); `ah browser` at a terminal reads the
/// configuration of the workspace it runs in, as every other command does.
pub(crate) fn pack_context() -> PackContext {
    let loaded = if crate::browser::daemon_hosted_run() {
        crate::config::load_host_config()
    } else {
        crate::config::load_config(None, None, None)
    };
    match loaded {
        Ok(config) => {
            let store = crate::extensions_resolve::resolution_store(&config);
            let enabled = crate::extensions_resolve::configured_effective_names(
                &config.resolved_json,
                &config.provenance,
                &store,
            )
            .into_iter()
            .collect();
            PackContext {
                store,
                enabled,
                config_error: None,
            }
        }
        Err(error) => PackContext {
            store: ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
                ah_extensions::extensions_store_roots(),
            ),
            enabled: std::collections::BTreeSet::new(),
            config_error: Some(format!("{error:#}")),
        },
    }
}
/// The `reason` the Electron host gives a refusal of a host outside the
/// pack's declared domains.
pub(crate) const OUTSIDE_PACK_DOMAINS: &str = "outside-pack-domains";

/// A pack run that passed the gate.
#[derive(Debug, Clone)]
pub(crate) struct PackRun {
    /// `<extension>/<pack>`.
    pub qualified_name: String,
    /// The script's name.
    pub script_name: String,
    /// The script's text, from the bytes the pack's hash covers.
    pub script: String,
    /// The pack's content hash.
    pub hash: String,
    /// `options.sitePack` for the Electron host.
    pub scope: Value,
}

/// Why the gate refused a run: the error code and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackRefusal {
    pub code: &'static str,
    pub message: String,
    /// The approval request the refusal names (raised, pending or
    /// rejected), when there is one.
    pub request: Option<String>,
}

impl std::fmt::Display for PackRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

pub use ah_extensions::site_pack::SitePackAuditRecord;

/// Append `record` to the audit log and the `ah_audit` tracing target
/// (`ah_extensions::site_pack::append_site_pack_audit`).
fn audit(record: &SitePackAuditRecord) {
    ah_extensions::site_pack::append_site_pack_audit(record);
}

/// Who asks for a run, for the approval request and the audit log: the agent
/// session the daemon runs it for, else the person at the terminal.
pub(crate) fn requester() -> String {
    match std::env::var("AH_SESSION_ID").ok().filter(|id| !id.trim().is_empty()) {
        Some(session) if crate::browser::daemon_hosted_run() => format!("session:{session}"),
        _ => "ah browser (person at the terminal)".to_string(),
    }
}

/// The trust gate (module docs). `Ok(Err(refusal))` is a refusal the run
/// reports; `Err` is a failure to decide (the daemon's database could not be
/// opened), which also refuses the run.
pub(crate) async fn gate(
    reference: &str,
    script_name: &str,
    profile: &str,
) -> std::result::Result<PackRun, PackRefusal> {
    gate_as(reference, script_name, profile, &requester(), true).await
}

/// [`gate`] for `requested_by`. With `audit_allowed` false an allowed
/// decision is not written to the audit log: the real-site suite asks the
/// gate before it loads a pack's site, and the run that follows (the
/// `run-script --pack` child) passes the gate again and audits that. A
/// refusal is always audited.
pub(crate) async fn gate_as(
    reference: &str,
    script_name: &str,
    profile: &str,
    requested_by: &str,
    audit_allowed: bool,
) -> std::result::Result<PackRun, PackRefusal> {
    let requested_by = requested_by.to_string();
    let refuse =
        |code: &'static str, message: String, hash: Option<String>, request: Option<String>| {
            audit(&SitePackAuditRecord {
                timestamp: Utc::now().to_rfc3339(),
                event: "run_refused".to_string(),
                pack: reference.to_string(),
                pack_hash: hash,
                script: Some(script_name.to_string()),
                profile: profile.to_string(),
                requested_by: requested_by.clone(),
                detail: format!("{code}: {message}"),
                approval_request: request.clone(),
            });
            PackRefusal {
                code,
                message,
                request,
            }
        };
    let context = pack_context();
    let resolved = match find_site_pack(&context.store, reference) {
        Ok(resolved) => resolved,
        Err(error) => return Err(refuse(SITE_PACK_INVALID, error.to_string(), None, None)),
    };
    // A bundled pack is disabled until a person enables its Extension
    // (SITE-AREQ2): signed is not the same as wanted.
    if resolved.source == ah_extensions::site_pack::SitePackSource::Bundled
        && !context.enabled.contains(&resolved.extension)
    {
        let message = format!(
            "bundled site pack {} is not enabled: a bundled pack runs only once a person enables \
             its Extension (`ah extensions enable {}`){}",
            resolved.qualified_name(),
            resolved.extension,
            context
                .config_error
                .as_deref()
                .map(|error| format!("; the configuration could not be read: {error}"))
                .unwrap_or_default()
        );
        return Err(refuse(
            SITE_PACK_DISABLED,
            message,
            Some(resolved.hash.clone()),
            None,
        ));
    }
    let script = match resolved.script_text(script_name) {
        Ok(script) => script,
        Err(error) => {
            return Err(refuse(
                SITE_PACK_INVALID,
                error.to_string(),
                Some(resolved.hash.clone()),
                None,
            ));
        }
    };
    let qualified = resolved.qualified_name();
    // Test-only: a pack's run confined to a loopback fixture host instead of
    // its declared domains (refused outside the test harness).
    let domains = match test_site_pack_redirect(&qualified) {
        Ok(None) => resolved.pack.normalized_domains(),
        Ok(Some(origin)) => {
            vec![origin.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string()]
        }
        Err(message) => {
            return Err(refuse(
                SITE_PACK_INVALID,
                message,
                Some(resolved.hash.clone()),
                None,
            ));
        }
    };
    let (basis, request) = if resolved.source.is_signed() {
        let basis = match &resolved.source {
            ah_extensions::site_pack::SitePackSource::Marketplace { publisher } => {
                format!("signed (marketplace, publisher {publisher})")
            }
            _ => "signed (bundled with Agent Harbor)".to_string(),
        };
        (basis, None)
    } else {
        match approval(&resolved, &requested_by).await {
            Ok(Approval::Approved {
                request_id,
                decided_by,
            }) => (format!("approved by {decided_by}"), Some(request_id)),
            Ok(Approval::Waiting { request_id, raised }) => {
                let message = format!(
                    "site pack {qualified} (version {}) is not signed, and no person has \
                     approved this version for a credentialed browser profile; approval request \
                     {request_id} {} in the inbox (category org.change)",
                    resolved.hash,
                    if raised {
                        "was raised and waits"
                    } else {
                        "waits"
                    }
                );
                return Err(refuse(
                    SITE_PACK_UNAPPROVED,
                    message,
                    Some(resolved.hash.clone()),
                    Some(request_id),
                ));
            }
            Ok(Approval::Rejected {
                request_id,
                decided_by,
                reason,
            }) => {
                let message = format!(
                    "site pack {qualified} (version {}) was rejected by {decided_by} (approval \
                     request {request_id}{}); a changed pack is a new version and asks again",
                    resolved.hash,
                    reason.map(|reason| format!(": {reason}")).unwrap_or_default()
                );
                return Err(refuse(
                    SITE_PACK_UNAPPROVED,
                    message,
                    Some(resolved.hash.clone()),
                    Some(request_id),
                ));
            }
            Err(error) => {
                let message = format!(
                    "site pack {qualified} is not signed and its approval could not be checked: \
                     {error:#}"
                );
                return Err(refuse(
                    SITE_PACK_UNAPPROVED,
                    message,
                    Some(resolved.hash.clone()),
                    None,
                ));
            }
        }
    };
    if audit_allowed {
        audit(&SitePackAuditRecord {
            timestamp: Utc::now().to_rfc3339(),
            event: "run_allowed".to_string(),
            pack: qualified.clone(),
            pack_hash: Some(resolved.hash.clone()),
            script: Some(script_name.to_string()),
            profile: profile.to_string(),
            requested_by,
            detail: basis,
            approval_request: request,
        });
    }
    Ok(PackRun {
        qualified_name: qualified.clone(),
        script_name: script_name.to_string(),
        script,
        hash: resolved.hash.clone(),
        scope: json!({
            "name": qualified,
            "domains": domains,
            "defaultMode": resolved.pack.effective_default_mode().as_str(),
        }),
    })
}

enum Approval {
    Approved {
        request_id: String,
        decided_by: String,
    },
    Waiting {
        request_id: String,
        raised: bool,
    },
    Rejected {
        request_id: String,
        decided_by: String,
        reason: Option<String>,
    },
}

/// The person's approval of the pack's exact version, from the daemon's
/// database (raising a request when there is none).
async fn approval(resolved: &ResolvedSitePack, requested_by: &str) -> Result<Approval> {
    use ah_rest_server::handlers::site_pack_approvals::{
        SitePackApproval, SitePackSubject, site_pack_approval,
    };
    let path = crate::browser_handoff::handoff_database_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let database =
        ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .map_err(|error| anyhow!("opening the daemon database {}: {error}", path.display()))?;
    let org = crate::browser_handoff::handoff_org_id();
    let tenant = ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(&org)
            .map_err(|error| anyhow!("the organization id: {error}"))?,
    );
    let pack = &resolved.pack;
    let subject = SitePackSubject {
        pack: resolved.qualified_name(),
        pack_hash: resolved.hash.clone(),
        extension_identity: resolved.extension_identity.clone(),
        source: resolved.source.label().to_string(),
        domains: pack.normalized_domains(),
        scripts: pack
            .scripts
            .iter()
            .map(|script| (script.name.clone(), script.path.clone()))
            .collect(),
        default_mode: pack.effective_default_mode().as_str().to_string(),
        terms_posture: pack.terms_posture.as_str().to_string(),
        login: pack.login.as_str().to_string(),
        location: resolved.dir.display().to_string(),
    };
    let decision = site_pack_approval(&database, &tenant, &subject, requested_by)
        .await
        .map_err(|error| anyhow!("{error}"))?;
    Ok(match decision {
        SitePackApproval::Approved {
            request_id,
            decided_by,
        } => Approval::Approved {
            request_id,
            decided_by,
        },
        SitePackApproval::Pending { request_id } => Approval::Waiting {
            request_id,
            raised: false,
        },
        SitePackApproval::Raised { request_id } => Approval::Waiting {
            request_id,
            raised: true,
        },
        SitePackApproval::Rejected {
            request_id,
            decided_by,
            reason,
        } => Approval::Rejected {
            request_id,
            decided_by,
            reason,
        },
    })
}

/// Audit the domain refusals of a finished pack run: each `site_mode_refused`
/// event the Electron host marked `outside-pack-domains`.
pub(crate) fn audit_run(run: &PackRun, profile: &str, events: &[Value]) {
    let requested_by = requester();
    for event in events {
        if event.get("type").and_then(Value::as_str) != Some("site_mode_refused")
            || event.get("reason").and_then(Value::as_str) != Some(OUTSIDE_PACK_DOMAINS)
        {
            continue;
        }
        let url = event.get("url").and_then(Value::as_str).unwrap_or_default();
        audit(&SitePackAuditRecord {
            timestamp: Utc::now().to_rfc3339(),
            event: "domain_refused".to_string(),
            pack: run.qualified_name.clone(),
            pack_hash: Some(run.hash.clone()),
            script: Some(run.script_name.clone()),
            profile: profile.to_string(),
            requested_by: requested_by.clone(),
            detail: format!("refused {url}: outside the pack's declared domains"),
            approval_request: None,
        });
    }
}

/// What writing (or removing) one pack's site-mode rules did to one profile
/// (`agent_browser_profiles::site_pack_rules`, SITE-AREQ4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackRulesChange {
    /// The profile's directory name.
    pub profile: String,
    /// `site-pack:<extension>/<pack>`.
    pub source: String,
    /// The sites a rule was added for, with the mode written.
    pub added: Vec<(String, agent_browser_profiles::SiteMode)>,
    /// The sites an existing rule already covered, with that rule's site.
    pub covered: Vec<(String, String)>,
    /// The sites whose rule was removed.
    pub removed: Vec<String>,
    /// Why the profile could not be changed.
    pub error: Option<String>,
}

impl PackRulesChange {
    /// The change as `ah extensions enable|disable --json` reports it.
    pub fn to_json(&self) -> Value {
        json!({
            "profile": self.profile,
            "source": self.source,
            "added": self.added.iter()
                .map(|(site, mode)| json!({ "site": site, "mode": mode.as_str() }))
                .collect::<Vec<_>>(),
            "covered": self.covered.iter()
                .map(|(site, by)| json!({ "site": site, "coveredBy": by }))
                .collect::<Vec<_>>(),
            "removed": self.removed,
            "error": self.error,
        })
    }
}

/// The site-mode rules each pack of `manifest` asks for: its source, its
/// normalized domains and its declared default mode.
pub(crate) fn manifest_pack_rules(
    manifest: &ah_extensions::ExtensionManifest,
) -> Vec<agent_browser_profiles::site_pack_rules::PackRules> {
    manifest
        .site_packs
        .iter()
        .map(|pack| agent_browser_profiles::site_pack_rules::PackRules {
            source: agent_browser_profiles::site_modes::site_pack_rule_source(
                &manifest.name,
                &pack.name,
            ),
            domains: pack
                .normalized_domains()
                .iter()
                .filter_map(|domain| {
                    agent_browser_profiles::site_modes::normalize_site(domain).ok()
                })
                .collect(),
            mode: pack.effective_default_mode(),
        })
        .collect()
}

/// Write (`enabled`) or remove the rules of every pack of `manifest` in every
/// Agent Browser Profile, one [`PackRulesChange`] per profile and pack: what
/// `ah extensions enable|disable` does for an Extension that declares site
/// packs (SITE-AREQ4; `specs/Extensions.md` § "Bundled packs (SP4)"). A
/// profile that cannot be changed is reported with its error and the others
/// are still changed.
pub(crate) fn sync_extension_pack_rules(
    manifest: &ah_extensions::ExtensionManifest,
    enabled: bool,
) -> Result<Vec<PackRulesChange>> {
    use agent_browser_profiles::site_pack_rules::{
        profile_dirs, remove_pack_rules, write_pack_rules,
    };
    let rules = manifest_pack_rules(manifest);
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let base = agent_browser_profiles::resolve_base_dir()
        .context("resolve the Agent Browser Profiles directory")?;
    let dirs =
        profile_dirs(&base).with_context(|| format!("list the profiles in {}", base.display()))?;
    let mut changes = Vec::new();
    for dir in dirs {
        let profile = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for pack in &rules {
            let mut change = PackRulesChange {
                profile: profile.clone(),
                source: pack.source.clone(),
                added: Vec::new(),
                covered: Vec::new(),
                removed: Vec::new(),
                error: None,
            };
            if enabled {
                match write_pack_rules(&dir, pack) {
                    Ok(written) => {
                        change.added = written.added;
                        change.covered = written.covered;
                    }
                    Err(error) => change.error = Some(error.to_string()),
                }
            } else {
                match remove_pack_rules(&dir, &pack.source) {
                    Ok(removed) => change.removed = removed,
                    Err(error) => change.error = Some(error.to_string()),
                }
            }
            changes.push(change);
        }
    }
    Ok(changes)
}

/// Give the new profile at `profile_dir` the rules of every enabled
/// Extension's site packs (a profile created after a pack was enabled gets
/// its rules, SITE-AREQ4). Fails when a rule cannot be written: a profile
/// missing an `operator-only` rule would let an agent reach a site whose
/// terms forbid agents.
pub(crate) fn apply_enabled_pack_rules(profile_dir: &std::path::Path) -> Result<()> {
    let context = pack_context();
    let layered = context.store.layered();
    for name in &context.enabled {
        let Ok(Some((manifest, _))) = layered.resolve(name) else {
            continue;
        };
        for pack in manifest_pack_rules(&manifest) {
            agent_browser_profiles::site_pack_rules::write_pack_rules(profile_dir, &pack).map_err(
                |error| {
                    anyhow!(
                        "the new profile {} could not be given the site-mode rules of {}: {error}",
                        profile_dir.display(),
                        pack.source
                    )
                },
            )?;
        }
    }
    Ok(())
}

/// The test-only variable that points a pack's health check and confinement
/// at a loopback fixture instead of the site it names:
/// `AH_TEST_SITE_PACK_REDIRECT=<extension>/<pack>=<origin>[,…]`, the origin
/// an `http(s)` URL on a loopback host (`*.localhost`, `127.0.0.1`, `::1`).
/// It exists so a bundled pack, whose domains are a real site's, is tested
/// against its fixtures without contacting the site and without editing the
/// shipped pack (`specs/Extensions.md` § "Bundled packs (SP4)").
pub(crate) const TEST_SITE_PACK_REDIRECT_ENV: &str = "AH_TEST_SITE_PACK_REDIRECT";

/// The loopback origin [`TEST_SITE_PACK_REDIRECT_ENV`] gives the pack
/// `qualified` (`<extension>/<pack>`): `Ok(None)` when the variable is unset
/// or does not name the pack. It is honored only under the test harness
/// (`ah_domain_types::test_harness::under_test_harness`: `NEXTEST` or
/// `AH_TEST_HARNESS`); anywhere else a set variable is refused (`Err`), so a
/// normal run never follows it, and so is a malformed entry or a target that
/// is not loopback.
pub(crate) fn test_site_pack_redirect(
    qualified: &str,
) -> std::result::Result<Option<url::Url>, String> {
    test_site_pack_redirect_with(
        qualified,
        std::env::var(TEST_SITE_PACK_REDIRECT_ENV).ok(),
        ah_domain_types::test_harness::under_test_harness(),
    )
}

/// [`test_site_pack_redirect`] with the variable's value and the harness
/// check injected.
pub(crate) fn test_site_pack_redirect_with(
    qualified: &str,
    value: Option<String>,
    under_test_harness: bool,
) -> std::result::Result<Option<url::Url>, String> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    if !under_test_harness {
        return Err(format!(
            "{TEST_SITE_PACK_REDIRECT_ENV} is set, but it is test-only configuration and this run \
             is not under the test harness; refusing to redirect any site pack (unset it)"
        ));
    }
    for entry in value.split(',').map(str::trim).filter(|entry| !entry.is_empty()) {
        let Some((pack, origin)) = entry.split_once('=') else {
            return Err(format!(
                "{TEST_SITE_PACK_REDIRECT_ENV} entry '{entry}' is not <extension>/<pack>=<origin>"
            ));
        };
        let url = url::Url::parse(origin.trim())
            .map_err(|error| format!("{TEST_SITE_PACK_REDIRECT_ENV} entry '{entry}': {error}"))?;
        let loopback = match url.host() {
            Some(url::Host::Domain(host)) => host == "localhost" || host.ends_with(".localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if !matches!(url.scheme(), "http" | "https") || !loopback {
            return Err(format!(
                "{TEST_SITE_PACK_REDIRECT_ENV} entry '{entry}' must name an http(s) origin on a \
                 loopback host"
            ));
        }
        if pack.trim() == qualified {
            return Ok(Some(url));
        }
    }
    Ok(None)
}

/// `url` (a pack's `health_check.url`) moved onto `origin`, keeping its path
/// and query.
pub(crate) fn redirected_url(url: &str, origin: &url::Url) -> std::result::Result<String, String> {
    let original = url::Url::parse(url).map_err(|error| format!("{url}: {error}"))?;
    let mut moved = origin.clone();
    moved.set_path(original.path());
    moved.set_query(original.query());
    Ok(moved.to_string())
}

#[cfg(test)]
mod redirect_tests {
    use super::*;

    const PACK: &str = "hosting/auction";

    #[test]
    fn the_redirect_is_followed_only_under_the_test_harness() {
        let value = Some(format!("{PACK}=http://auction.localhost:8123"));
        let redirected = test_site_pack_redirect_with(PACK, value.clone(), true).unwrap();
        assert_eq!(
            redirected.unwrap().as_str(),
            "http://auction.localhost:8123/"
        );
        assert!(
            test_site_pack_redirect_with("other/pack", value.clone(), true)
                .unwrap()
                .is_none()
        );
        let refused = test_site_pack_redirect_with(PACK, value, false).unwrap_err();
        assert!(refused.contains("not under the test harness"), "{refused}");
        assert!(test_site_pack_redirect_with(PACK, None, false).unwrap().is_none());
    }

    #[test]
    fn a_redirect_to_a_non_loopback_host_or_a_malformed_entry_is_refused() {
        for value in [
            format!("{PACK}=https://www.example.com"),
            format!("{PACK}=ftp://auction.localhost"),
            format!("{PACK}=http://localhost.example"),
            "no-equals-sign".to_string(),
        ] {
            assert!(
                test_site_pack_redirect_with(PACK, Some(value.clone()), true).is_err(),
                "{value}"
            );
        }
        for value in [
            format!("{PACK}=http://127.0.0.1:9"),
            format!("{PACK}=http://[::1]:9"),
        ] {
            assert!(
                test_site_pack_redirect_with(PACK, Some(value.clone()), true).unwrap().is_some()
            );
        }
    }

    #[test]
    fn a_redirected_url_keeps_its_path_and_query() {
        let origin = url::Url::parse("http://auction.localhost:8123").unwrap();
        assert_eq!(
            redirected_url("https://www.shop.example/sb/?page=2", &origin).unwrap(),
            "http://auction.localhost:8123/sb/?page=2"
        );
    }
}
