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
//! 2. lets it run when it is **signed**: bundled with Agent Harbor, or
//!    installed from the Marketplace with its signature verified and its
//!    bytes unchanged since;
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

use std::io::Write as _;
use std::path::PathBuf;

use ah_extensions::site_pack::{ResolvedSitePack, find_site_pack};
use anyhow::{Context as _, Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The error code of a run refused because the pack's version is neither
/// signed nor approved by a person.
pub(crate) const SITE_PACK_UNAPPROVED: &str = "SITE_PACK_UNAPPROVED";
/// The error code of a pack that cannot be found or loaded.
pub(crate) const SITE_PACK_INVALID: &str = "SITE_PACK_INVALID";
/// The basename of the site-pack audit log, in the Extensions store root.
pub(crate) const SITE_PACK_AUDIT_LOG: &str = "site-pack-audit.jsonl";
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
}

impl std::fmt::Display for PackRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// One line of the site-pack audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePackAuditRecord {
    /// RFC 3339.
    pub timestamp: String,
    /// `run_allowed`, `run_refused` or `domain_refused`.
    pub event: String,
    /// `<extension>/<pack>`.
    pub pack: String,
    /// The pack's content hash, when the pack loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_hash: Option<String>,
    /// The script, when one was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// The browser profile.
    pub profile: String,
    /// Who asked: the agent session, or the person at the terminal.
    pub requested_by: String,
    /// Why (the trust basis of an allowed run, the refusal's code, the
    /// refused URL).
    pub detail: String,
    /// The approval request involved, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request: Option<String>,
}

/// The site-pack audit log's path.
pub(crate) fn audit_log_path() -> PathBuf {
    ah_extensions::extensions_store_root().join(SITE_PACK_AUDIT_LOG)
}

/// Append `record` to the audit log and the `ah_audit` tracing target. A
/// failure to persist is reported through tracing and never changes the
/// run's own outcome.
fn audit(record: &SitePackAuditRecord) {
    tracing::warn!(
        target: "ah_audit",
        event = %record.event,
        pack = %record.pack,
        profile = %record.profile,
        requested_by = %record.requested_by,
        detail = %record.detail,
        "site pack"
    );
    let path = audit_log_path();
    let result = (|| -> Result<()> {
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
    let requested_by = requester();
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
                approval_request: request,
            });
            PackRefusal { code, message }
        };
    let store = ah_extensions::builtin::InstalledWithBuiltins::with_default_ah_lib(
        ah_extensions::extensions_store_roots(),
    );
    let resolved = match find_site_pack(&store, reference) {
        Ok(resolved) => resolved,
        Err(error) => return Err(refuse(SITE_PACK_INVALID, error.to_string(), None, None)),
    };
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
    Ok(PackRun {
        qualified_name: qualified.clone(),
        script_name: script_name.to_string(),
        script,
        hash: resolved.hash.clone(),
        scope: json!({
            "name": qualified,
            "domains": resolved.pack.normalized_domains(),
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
