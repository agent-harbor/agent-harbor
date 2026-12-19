// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud fit` and the fit flags `ah cloud env apply` and `status` share
//! (`specs/Cloud-Environments.md` § Commands, § Fit; CENV-AREQ5, CENV-D7).
//!
//! The rule and the tiers are `ah_cloud_sessions::fit`'s; this module finds
//! the baseline, picks the tier per service and prints the verdict.

use std::path::{Path, PathBuf};

use ah_cloud_sessions::fit::{self, Assessment, BASELINE_ENV, Baseline, Tier};
use ah_cloud_sessions::{Declaration, DeclarationError, ServiceId};
use clap::Args;
use serde_json::{Value, json};

use super::commands::CloudCommandFailed;
use crate::rest_cli::{write_stderr_line, write_stdout_line};

/// The stable code of a selection the gate refuses (exit 19).
pub const UNFIT: &str = "unfit";

/// The stable code of a baseline that cannot be read (exit 2).
pub const INVALID_BASELINE: &str = "invalid_baseline";

/// Where the measurements come from and which plan tier is checked.
#[derive(Args, Clone, Debug, Default)]
pub struct FitSourceArgs {
    /// Track B's fit baseline (`reprobuild-pm.cloud-fit-baseline.v1`).
    /// Default: `$AH_CLOUD_FIT_BASELINE`, else the newest
    /// `Measurements/*-Workspace-Cloud-Fit-Baseline.json` of a reprobuild-pm
    /// checkout in or beside the workspace root; with none, every selection
    /// is unmeasured (applied with a warning)
    #[arg(long, value_name = "PATH")]
    pub baseline: Option<PathBuf>,
    /// The plan tier to check its service against (default: the service's
    /// smallest plan): codex-plus, codex-pro, copilot-default,
    /// antigravity-ultra, claude-code-web, cursor-cloud
    #[arg(long, value_name = "ID")]
    pub tier: Option<String>,
}

impl FitSourceArgs {
    /// The `--tier` given, checked to exist.
    pub fn tier(&self, json: bool) -> Result<Option<&'static Tier>, CloudCommandFailed> {
        self.tier
            .as_deref()
            .map(|id| {
                fit::tier(id).ok_or_else(|| {
                    CloudCommandFailed::new(
                        "usage",
                        format!("no tier {id:?} (tiers: {})", fit::tier_ids()),
                        json,
                    )
                })
            })
            .transpose()
    }

    /// The baseline: `--baseline`, else [`BASELINE_ENV`], else the one
    /// discovered from `root`. `None` when none is named or found. A named or
    /// discovered file that cannot be read is an error, never silently
    /// unmeasured.
    pub fn load(&self, root: &Path, json: bool) -> Result<Option<Baseline>, CloudCommandFailed> {
        let path = self
            .baseline
            .clone()
            .or_else(|| std::env::var_os(BASELINE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from))
            .or_else(|| fit::discover_baseline(root));
        path.map(|p| {
            Baseline::load(&p)
                .map_err(|e| CloudCommandFailed::new(INVALID_BASELINE, e.to_string(), json))
        })
        .transpose()
    }
}

/// `--tier` must belong to one of `services`.
pub fn check_tier_service(
    tier: Option<&'static Tier>,
    services: &[ServiceId],
    json: bool,
) -> Result<(), CloudCommandFailed> {
    match tier {
        Some(t) if !services.contains(&t.service) => Err(CloudCommandFailed::new(
            "usage",
            format!(
                "--tier {} is a {} tier, and {} is not among the services checked",
                t.id, t.service, t.service
            ),
            json,
        )),
        _ => Ok(()),
    }
}

/// An assessment as JSON: the verdict, the tier and the figures.
pub fn assessment_json(a: &Assessment) -> Value {
    json!({
        "selector": a.selector,
        "tier": a.tier.id,
        "tier_name": a.tier.name,
        "tier_hardware": {
            "vcpu": a.tier.vcpu, "ram_gib": a.tier.ram_gib,
            "swap_gib": a.tier.swap_gib, "disk_gib": a.tier.disk_gib,
        },
        "verdict": a.verdict,
        "refused": a.refused(),
        "baseline": a.baseline,
        "message": a.refusal().or_else(|| a.warning()),
        "repos": a.repos.iter().map(|r| json!({
            "repo": r.repo, "scope": r.scope, "verdict": r.verdict,
            "disk": { "need": r.disk.need, "lower_bound": r.disk.lower_bound, "capacity": a.tier.disk_bytes() },
            "memory": { "need": r.memory.need, "lower_bound": r.memory.lower_bound, "capacity": a.tier.ram_bytes() },
            "shortfalls": r.shortfalls,
        })).collect::<Vec<_>>(),
    })
}

/// Print a warning on stderr (stdout stays the command's answer, JSON
/// included).
pub fn warn(text: &str, json: bool) -> Result<(), CloudCommandFailed> {
    write_stderr_line(format!("warning: {text}"))
        .map_err(|e| CloudCommandFailed::new("output", format!("{e:#}"), json))
}

/// `ah cloud fit`.
#[derive(Args, Clone, Debug)]
pub struct FitArgs {
    /// A declared environment (its bundle selector and services), or a
    /// bundle selector (a repository or project of the baseline)
    pub target: String,
    /// The declaration file (default: `.agents/cloud-environments.toml` in
    /// the current directory or its nearest parent that has one; none is
    /// needed for a selector)
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub fit: FitSourceArgs,
}

/// The declaration and its root, when there is one.
fn declaration(
    file: Option<&Path>,
    json: bool,
) -> Result<Option<(PathBuf, Declaration)>, CloudCommandFailed> {
    let failed =
        |e: &DeclarationError| CloudCommandFailed::new("invalid_declaration", e.to_string(), json);
    if let Some(file) = file {
        let d = Declaration::load(file).map_err(|e| failed(&e))?;
        return Ok(Some((super::env::workspace_root(file), d)));
    }
    let cwd = std::env::current_dir().map_err(|e| {
        CloudCommandFailed::new(
            "usage",
            format!("cannot read the current directory: {e}"),
            json,
        )
    })?;
    match Declaration::discover(&cwd) {
        Ok((path, d)) => Ok(Some((super::env::workspace_root(&path), d))),
        Err(DeclarationError::NotFound { .. }) => Ok(None),
        Err(e) => Err(failed(&e)),
    }
}

/// Run `ah cloud fit`: the verdict and figures per service; exits 0 whatever
/// the verdict (the gate is `env apply`'s).
pub fn run(
    args: &FitArgs,
    service: Option<ServiceId>,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    let explicit_tier = args.fit.tier(json)?;
    let declared = declaration(args.file.as_deref(), json)?;
    let env = declared.as_ref().and_then(|(_, d)| d.environments.get(&args.target));
    let root = match &declared {
        Some((root, _)) => root.clone(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let selector = env.map_or(args.target.as_str(), |e| e.bundle.selector.as_str());
    let services: Vec<ServiceId> = match (service, explicit_tier) {
        (Some(id), _) => vec![id],
        (None, Some(t)) => vec![t.service],
        (None, None) => env.map_or_else(|| ServiceId::ALL.to_vec(), |e| e.declared_services()),
    };
    check_tier_service(explicit_tier, &services, json)?;
    let baseline = args.fit.load(&root, json)?;
    let assessments: Vec<(ServiceId, Assessment)> = services
        .iter()
        .map(|id| {
            (
                *id,
                Assessment::new(
                    selector,
                    fit::tier_for(*id, explicit_tier),
                    baseline.as_ref(),
                ),
            )
        })
        .collect();
    let print = |text: String| {
        write_stdout_line(text)
            .map_err(|e| CloudCommandFailed::new("output", format!("{e:#}"), json))
    };
    if json {
        let rows: Vec<Value> = assessments
            .iter()
            .map(|(id, a)| {
                let mut v = assessment_json(a);
                v["service"] = json!(id);
                v
            })
            .collect();
        let out = json!({
            "environment": env.map(|e| e.name.clone()),
            "selector": selector,
            "baseline": baseline.as_ref().map(|b| b.path.clone()),
            "fit": rows,
        });
        return print(
            serde_json::to_string_pretty(&out)
                .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?,
        );
    }
    match &baseline {
        Some(b) => print(format!("baseline: {}", b.path.display()))?,
        None => print("baseline: none found".to_string())?,
    }
    for (id, a) in &assessments {
        let figures = a
            .repos
            .iter()
            .map(|r| {
                let need = |n: Option<u64>, lb: Option<u64>| match (n, lb) {
                    (Some(n), _) => fit::gib(n),
                    (None, Some(lb)) => format!(">= {}", fit::gib(lb)),
                    (None, None) => "unmeasured".to_string(),
                };
                format!(
                    "{}: disk {} of {} GiB, RAM {} of {} GiB",
                    r.repo,
                    need(r.disk.need, r.disk.lower_bound),
                    a.tier.disk_gib,
                    need(r.memory.need, r.memory.lower_bound),
                    a.tier.ram_gib
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        print(format!(
            "{selector} on {id} ({}): {}{}{}",
            a.tier.name,
            a.verdict.as_str(),
            if figures.is_empty() { "" } else { " — " },
            figures
        ))?;
        if let Some(message) = a.refusal().or_else(|| a.warning()) {
            print(format!("  {message}"))?;
        }
    }
    Ok(())
}
