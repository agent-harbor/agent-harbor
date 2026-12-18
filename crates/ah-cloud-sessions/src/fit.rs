// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fit gating: whether an environment's bundle selection fits a service
//! tier's hardware (`specs/Cloud-Environments.md` § Fit, CENV-AREQ5,
//! CENV-D7).
//!
//! The measurements are Track B's workspace baseline
//! (`reprobuild-pm.cloud-fit-baseline.v1`, reprobuild-pm
//! `Measurements/*-Workspace-Cloud-Fit-Baseline.json`). The baseline's fields
//! are mapped to figures exactly as the cloud-fit monitor's `records.mjs`
//! maps them, and the verdict is a port of its `fit.mjs`
//! (`specs/Workspace-Cloud-Fit-Monitor.md` § Record format, item 3, and §
//! Fit verdicts), so `ah cloud fit` and the panel report the same verdict
//! and figures (CFM-M7). `tests/fit.rs` checks the port against verdicts
//! `fit.mjs` computed for the same fixtures.
//!
//! The gate ([`Assessment::refused`]) refuses a selection whose need exceeds
//! the tier's capacity (`does-not-fit`) and one that fits only inside the
//! 10% headroom the spec requires (`fits-with-tuning`). A partly measured
//! (`incomplete`) or unmeasured selection is allowed with a warning.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::service::ServiceId;

/// Bytes in a GiB: tiers are stated in GiB (2^30 bytes), as in `fit.mjs`.
pub const GIB: f64 = 1_073_741_824.0;

/// The headroom the gate requires, percent (`fit.mjs` `DEFAULT_HEADROOM`).
pub const DEFAULT_HEADROOM_PCT: f64 = 10.0;

/// The baseline document format this module reads.
pub const BASELINE_SCHEMA: &str = "reprobuild-pm.cloud-fit-baseline.v1";

/// The file name suffix of Track B's baselines in reprobuild-pm's
/// `Measurements/`.
pub const BASELINE_FILE_SUFFIX: &str = "-Workspace-Cloud-Fit-Baseline.json";

/// The environment variable naming a baseline file when `--baseline` is not
/// given.
pub const BASELINE_ENV: &str = "AH_CLOUD_FIT_BASELINE";

/// A baseline larger than this is refused unread (the 2026-12-15 baseline of
/// ~200 repositories is ~0.5 MiB).
const MAX_BASELINE_BYTES: u64 = 64 * 1024 * 1024;

/// A cloud service's hardware envelope.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Tier {
    /// Stable id (`--tier`), as `fit.mjs` names it.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// The service the tier belongs to.
    pub service: ServiceId,
    /// vCPUs.
    pub vcpu: u32,
    /// RAM, GiB.
    pub ram_gib: f64,
    /// Swap, GiB (never counted by the verdict).
    pub swap_gib: f64,
    /// Usable disk, GiB.
    pub disk_gib: f64,
}

impl Tier {
    /// The disk capacity in bytes (as `fit.mjs` computes it, in f64).
    pub fn disk_bytes(&self) -> f64 {
        self.disk_gib * GIB
    }

    /// The RAM capacity in bytes.
    pub fn ram_bytes(&self) -> f64 {
        self.ram_gib * GIB
    }
}

/// The tiers, kept identical to `fit.mjs` `DEFAULT_TIERS` (the hardware
/// table of `specs/3rd-Party-Agents/Cloud-Coding-Agents-Summary.md` as of
/// 2026-12-16), in its order. A service's first tier here is its default
/// tier ([`default_tier`]).
pub const TIERS: [Tier; 6] = [
    Tier {
        id: "codex-plus",
        name: "Codex Plus",
        service: ServiceId::Codex,
        vcpu: 2,
        ram_gib: 8.0,
        swap_gib: 0.0,
        disk_gib: 8.0,
    },
    Tier {
        id: "copilot-default",
        name: "Copilot default (private)",
        service: ServiceId::Copilot,
        vcpu: 2,
        ram_gib: 8.0,
        swap_gib: 0.0,
        disk_gib: 14.0,
    },
    Tier {
        id: "antigravity-ultra",
        name: "Antigravity Ultra",
        service: ServiceId::Antigravity,
        vcpu: 4,
        ram_gib: 15.0,
        swap_gib: 7.0,
        disk_gib: 90.0,
    },
    Tier {
        id: "claude-code-web",
        name: "Claude Code Web",
        service: ServiceId::Claude,
        vcpu: 4,
        ram_gib: 16.0,
        swap_gib: 0.0,
        disk_gib: 30.0,
    },
    Tier {
        id: "codex-pro",
        name: "Codex Pro/Business/Enterprise",
        service: ServiceId::Codex,
        vcpu: 4,
        ram_gib: 16.0,
        swap_gib: 0.0,
        disk_gib: 32.0,
    },
    Tier {
        id: "cursor-cloud",
        name: "Cursor Cloud",
        service: ServiceId::Cursor,
        vcpu: 4,
        ram_gib: 15.6,
        swap_gib: 0.0,
        disk_gib: 247.0,
    },
];

/// The tier a service is checked against unless `--tier` names another: its
/// smallest plan's (Codex Plus for Codex).
pub fn default_tier(service: ServiceId) -> &'static Tier {
    TIERS
        .iter()
        .find(|t| t.service == service)
        .expect("every service has a tier in TIERS")
}

/// The tier `id` names, if it exists.
pub fn tier(id: &str) -> Option<&'static Tier> {
    TIERS.iter().find(|t| t.id == id)
}

/// Every tier id, comma-separated (for error messages).
pub fn tier_ids() -> String {
    TIERS.iter().map(|t| t.id).collect::<Vec<_>>().join(", ")
}

/// A baseline that could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BaselineError {
    /// The file could not be read.
    #[error("cannot read the fit baseline {path}: {reason}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The file is not a baseline document.
    #[error("{path} is not a {BASELINE_SCHEMA} document: {reason}")]
    Invalid {
        /// The file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

/// A repository's figures, in bytes (`records.mjs` names in comments).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Figures {
    /// `bundle.nixUnpacked`.
    pub nix_unpacked: Option<u64>,
    /// `bundle.nixCompressed`.
    pub nix_compressed: Option<u64>,
    /// `bundle.sourcesUnpacked`.
    pub sources_unpacked: Option<u64>,
    /// `bundle.sourcesCompressed`.
    pub sources_compressed: Option<u64>,
    /// `bundle.restorePeak`.
    pub restore_peak: Option<u64>,
    /// `disk.clean`.
    pub disk_clean: Option<u64>,
    /// `disk.incremental`.
    pub disk_incremental: Option<u64>,
    /// `disk.steady`.
    pub disk_steady: Option<u64>,
    /// `memory.buildPeak`.
    pub build_peak: Option<u64>,
    /// `memory.testPeak`.
    pub test_peak: Option<u64>,
}

impl Figures {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One repository of a baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BaselineRepo {
    /// The repository's name.
    pub repo: String,
    /// The last component of its workspace path (`''` when none).
    pub scope: String,
    /// The commit it was measured at (`probe.revs[<repo>]`, else `head`).
    pub commit: String,
    /// The projects the baseline lists it under.
    pub projects: Vec<String>,
    /// Its figures.
    pub figures: Figures,
    /// `status.testsRan`: `Some(false)` when the tests did not run to a
    /// verdict, which leaves the memory need unknown.
    pub tests_ran: Option<bool>,
}

/// A parsed baseline: its repositories that carry a figure (an entry with
/// none, or a malformed one, is skipped, as `records.mjs` rejects it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Baseline {
    /// Where it was read from.
    pub path: PathBuf,
    /// Its repositories.
    pub repos: Vec<BaselineRepo>,
}

/// A non-negative integer that is exact in an f64 (`records.mjs` `bytes`).
fn bytes(v: Option<&Value>) -> Option<u64> {
    const MAX_SAFE: u64 = (1 << 53) - 1;
    v?.as_u64().filter(|n| *n <= MAX_SAFE)
}

/// `[A-Za-z0-9._/-]{1,128}`, the record name rule of `records.mjs`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

/// The last component of a workspace path, as a record scope.
fn scope_of_workspace(path: Option<&Value>) -> String {
    let last = path
        .and_then(Value::as_str)
        .and_then(|p| p.split(['/', '\\']).rfind(|c| !c.is_empty()))
        .unwrap_or("");
    if valid_name(last) {
        last.to_string()
    } else {
        String::new()
    }
}

impl Baseline {
    /// Parse a baseline document's text; `path` is only reported.
    pub fn parse(text: &str, path: &Path) -> Result<Self, BaselineError> {
        let invalid = |reason: String| BaselineError::Invalid {
            path: path.to_path_buf(),
            reason,
        };
        let doc: Value = serde_json::from_str(text).map_err(|e| invalid(e.to_string()))?;
        if doc.get("schema").and_then(Value::as_str) != Some(BASELINE_SCHEMA) {
            return Err(invalid(format!("its `schema` is not {BASELINE_SCHEMA:?}")));
        }
        let entries = doc
            .get("repos")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("no `repos` array".into()))?;
        let repos = entries.iter().filter_map(Self::repo).collect();
        Ok(Self {
            path: path.to_path_buf(),
            repos,
        })
    }

    /// One `repos[]` entry, mapped as `records.mjs` `recordsFromBaseline`
    /// maps it; `None` for an entry it would reject.
    fn repo(r: &Value) -> Option<BaselineRepo> {
        let name = r.get("repo")?.as_str()?;
        if !valid_name(name) {
            return None;
        }
        let probe = r.get("probe").filter(|p| p.is_object());
        let commit = probe
            .and_then(|p| p.get("revs"))
            .and_then(|revs| revs.get(name))
            .and_then(Value::as_str)
            .or_else(|| r.get("head").and_then(Value::as_str))?
            .to_ascii_lowercase();
        if !(7..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let phase = |name: &str| probe.and_then(|p| p.get("phases")).and_then(|ph| ph.get(name));
        let field = |k: &str| bytes(r.get(k));
        let figures = Figures {
            nix_unpacked: field("nix_half_unpacked")
                .or_else(|| field("nix_half_unpacked_root_only")),
            nix_compressed: field("nix_half_zstd19_derived"),
            sources_unpacked: field("sources_half_unpacked"),
            sources_compressed: field("sources_half_zstd19"),
            restore_peak: field("restore_peak_storage"),
            disk_clean: field("work_disk_growth"),
            disk_incremental: field("headroom").or_else(|| field("incr_cycle_growth_max")),
            disk_steady: field("steady_storage"),
            build_peak: bytes(phase("build").and_then(|b| b.get("peak_anon"))),
            test_peak: bytes(phase("test").and_then(|t| t.get("peak_anon")))
                .or_else(|| probe.and_then(|_| field("peak_anon"))),
        };
        if figures.is_empty() {
            return None;
        }
        let tests_ran = probe.and_then(|_| r.get("tests_ran")).and_then(Value::as_bool);
        let projects = r
            .get("projects")
            .and_then(Value::as_array)
            .map(|ps| ps.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        Some(BaselineRepo {
            repo: name.to_string(),
            scope: scope_of_workspace(r.get("workspace")),
            commit,
            projects,
            figures,
            tests_ran,
        })
    }

    /// Read and parse the baseline at `path`.
    pub fn load(path: &Path) -> Result<Self, BaselineError> {
        let read = |reason: String| BaselineError::Read {
            path: path.to_path_buf(),
            reason,
        };
        let size = std::fs::metadata(path).map_err(|e| read(e.to_string()))?.len();
        if size > MAX_BASELINE_BYTES {
            return Err(read(format!(
                "{size} bytes is over the {MAX_BASELINE_BYTES}-byte limit"
            )));
        }
        let text = std::fs::read_to_string(path).map_err(|e| read(e.to_string()))?;
        Self::parse(&text, path)
    }

    /// The repositories `selector` names: those whose name is the selector,
    /// else those listed under a project of that name.
    pub fn matching(&self, selector: &str) -> Vec<&BaselineRepo> {
        let by_name: Vec<_> = self.repos.iter().filter(|r| r.repo == selector).collect();
        if !by_name.is_empty() {
            return by_name;
        }
        self.repos.iter().filter(|r| r.projects.iter().any(|p| p == selector)).collect()
    }
}

/// The newest `*-Workspace-Cloud-Fit-Baseline.json` (by its dated name) in
/// reprobuild-pm's `Measurements/` beside or under `root`: `<root>/Measurements`
/// (the root is reprobuild-pm), `<root>/reprobuild-pm/Measurements` and
/// `<root>/../reprobuild-pm/Measurements`, the first directory that holds one.
pub fn discover_baseline(root: &Path) -> Option<PathBuf> {
    let candidates = [
        root.join("Measurements"),
        root.join("reprobuild-pm/Measurements"),
        root.join("../reprobuild-pm/Measurements"),
    ];
    candidates.iter().find_map(|dir| {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(BASELINE_FILE_SUFFIX))
            })
            .collect();
        found.sort();
        found.pop()
    })
}

/// A fit verdict (`fit.mjs` `Verdict`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// No figure.
    Unmeasured,
    /// What is known fits, but a need is not known.
    Incomplete,
    /// Both needs known and within (100 − headroom)% of capacity.
    Fits,
    /// Within capacity, but inside the headroom.
    FitsWithTuning,
    /// A need, or a lower bound of one, exceeds capacity.
    DoesNotFit,
}

impl Verdict {
    /// The verdict as the panel spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unmeasured => "unmeasured",
            Self::Incomplete => "incomplete",
            Self::Fits => "fits",
            Self::FitsWithTuning => "fits-with-tuning",
            Self::DoesNotFit => "does-not-fit",
        }
    }

    /// How strongly the gate objects: the worst of several matched
    /// repositories decides (`DoesNotFit` > `FitsWithTuning` > `Incomplete`
    /// > `Unmeasured` > `Fits`).
    const fn severity(self) -> u8 {
        match self {
            Self::Fits => 0,
            Self::Unmeasured => 1,
            Self::Incomplete => 2,
            Self::FitsWithTuning => 3,
            Self::DoesNotFit => 4,
        }
    }
}

/// A need (`fit.mjs` `Need`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Need {
    /// The need, when it is known.
    pub need: Option<u64>,
    /// The largest known term (or the need, when known).
    pub lower_bound: Option<u64>,
}

fn sum(parts: &[Option<u64>]) -> (u64, usize) {
    parts.iter().flatten().fold((0, 0), |(s, n), v| (s.saturating_add(*v), n + 1))
}

/// The disk need: max(steady need, restore peak). The steady need is
/// `disk.steady`, else the unpacked bundle parts + `disk.clean` +
/// `disk.incremental` once `disk.clean` is known; the restore peak is
/// `bundle.restorePeak`, else the unpacked parts + the compressed parts.
pub fn disk_need(f: &Figures) -> Need {
    // The native store half never appears in a baseline; `records.mjs` maps
    // none, so the unpacked parts are the Nix and sources halves.
    let (unpacked, n_unpacked) = sum(&[f.nix_unpacked, f.sources_unpacked]);
    let (compressed, _) = sum(&[f.nix_compressed, f.sources_compressed]);
    let steady = match (f.disk_steady, f.disk_clean) {
        (Some(s), _) => Some(s),
        (None, Some(clean)) => {
            Some(unpacked.saturating_add(clean).saturating_add(f.disk_incremental.unwrap_or(0)))
        }
        (None, None) => None,
    };
    let restore = f
        .restore_peak
        .or_else(|| (n_unpacked > 0).then(|| unpacked.saturating_add(compressed)));
    let lower = [steady, restore, (n_unpacked > 0).then_some(unpacked)]
        .into_iter()
        .flatten()
        .max();
    match steady {
        None => Need {
            need: None,
            lower_bound: lower,
        },
        Some(s) => {
            let need = s.max(restore.unwrap_or(0));
            Need {
                need: Some(need),
                lower_bound: Some(lower.unwrap_or(0).max(need)),
            }
        }
    }
}

/// The memory need: max(build peak, test peak); known when the test peak is
/// known and the tests ran to a verdict.
pub fn memory_need(f: &Figures, tests_ran: Option<bool>) -> Need {
    let lower = [f.build_peak, f.test_peak].into_iter().flatten().max();
    let known = f.test_peak.is_some() && tests_ran != Some(false);
    Need {
        need: if known { lower } else { None },
        lower_bound: lower,
    }
}

/// A resource the gate compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resource {
    /// Disk.
    Disk,
    /// RAM (swap not counted).
    Ram,
}

impl Resource {
    /// The resource as messages name it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disk => "disk",
            Self::Ram => "RAM",
        }
    }
}

/// One resource that keeps a selection out of a tier.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Shortfall {
    /// The resource.
    pub resource: Resource,
    /// The measured need (or its lower bound), bytes.
    pub measured: u64,
    /// The tier's capacity, bytes.
    pub capacity: u64,
    /// The most the need may be: capacity, or capacity less the headroom
    /// when the need is within capacity.
    pub limit: u64,
    /// Whether the need exceeds the capacity itself (else only the
    /// headroom).
    pub over_capacity: bool,
}

/// One repository's verdict for one tier (`fit.mjs` `FitResult`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FitResult {
    /// The repository.
    pub repo: String,
    /// Its scope.
    pub scope: String,
    /// The verdict.
    pub verdict: Verdict,
    /// Disk need.
    pub disk: Need,
    /// Memory need.
    pub memory: Need,
    /// What keeps it out (empty unless `does-not-fit` or
    /// `fits-with-tuning`).
    pub shortfalls: Vec<Shortfall>,
}

/// `fit.mjs` `fitFor`: one repository against one tier.
pub fn fit_for(repo: &BaselineRepo, tier: &Tier, headroom_pct: f64) -> FitResult {
    let disk = disk_need(&repo.figures);
    let memory = memory_need(&repo.figures, repo.tests_ran);
    let disk_cap = tier.disk_bytes();
    let ram_cap = tier.ram_bytes();
    let margin = 1.0 - headroom_pct.clamp(0.0, 100.0) / 100.0;
    // Precision: needs are at most 2^53 − 1, so `as f64` is exact; the
    // comparison is the one `fit.mjs` makes in JavaScript numbers.
    #[allow(clippy::cast_precision_loss)]
    let over = |v: Option<u64>, cap: f64| v.is_some_and(|v| v as f64 > cap);
    let mut shortfalls = Vec::new();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let push =
        |out: &mut Vec<Shortfall>, resource, measured: u64, cap: f64, limit: f64, over_capacity| {
            out.push(Shortfall {
                resource,
                measured,
                capacity: cap as u64,
                limit: limit as u64,
                over_capacity,
            });
        };
    let verdict = if disk.lower_bound.is_none() && memory.lower_bound.is_none() {
        Verdict::Unmeasured
    } else if over(disk.lower_bound, disk_cap) || over(memory.lower_bound, ram_cap) {
        for (resource, need, cap) in [
            (Resource::Disk, disk.lower_bound, disk_cap),
            (Resource::Ram, memory.lower_bound, ram_cap),
        ] {
            if let Some(v) = need.filter(|_| over(need, cap)) {
                push(&mut shortfalls, resource, v, cap, cap, true);
            }
        }
        Verdict::DoesNotFit
    } else if disk.need.is_none() || memory.need.is_none() {
        Verdict::Incomplete
    } else if over(disk.need, disk_cap * margin) || over(memory.need, ram_cap * margin) {
        for (resource, need, cap) in [
            (Resource::Disk, disk.need, disk_cap),
            (Resource::Ram, memory.need, ram_cap),
        ] {
            if let Some(v) = need.filter(|_| over(need, cap * margin)) {
                push(&mut shortfalls, resource, v, cap, cap * margin, false);
            }
        }
        Verdict::FitsWithTuning
    } else {
        Verdict::Fits
    };
    FitResult {
        repo: repo.repo.clone(),
        scope: repo.scope.clone(),
        verdict,
        disk,
        memory,
        shortfalls,
    }
}

/// A selection's fit on one service tier: the gate's decision.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Assessment {
    /// The bundle selector.
    pub selector: String,
    /// The tier.
    pub tier: &'static Tier,
    /// The worst verdict of the matched repositories (`unmeasured` when
    /// none matched or no baseline was read).
    pub verdict: Verdict,
    /// The baseline read, if any.
    pub baseline: Option<PathBuf>,
    /// Each matched repository's verdict.
    pub repos: Vec<FitResult>,
}

/// Bytes as GiB with two decimals (`21.00 GiB`).
#[allow(clippy::cast_precision_loss)]
pub fn gib(n: u64) -> String {
    format!("{:.2} GiB", n as f64 / GIB)
}

impl Assessment {
    /// Assess `selector` on `tier` against `baseline` (`None`: no baseline
    /// was found, so the selection is unmeasured).
    pub fn new(selector: &str, tier: &'static Tier, baseline: Option<&Baseline>) -> Self {
        let repos: Vec<FitResult> = baseline
            .map(|b| {
                b.matching(selector)
                    .into_iter()
                    .map(|r| fit_for(r, tier, DEFAULT_HEADROOM_PCT))
                    .collect()
            })
            .unwrap_or_default();
        let verdict = repos
            .iter()
            .map(|r| r.verdict)
            .max_by_key(|v| v.severity())
            .unwrap_or(Verdict::Unmeasured);
        Self {
            selector: selector.to_string(),
            tier,
            verdict,
            baseline: baseline.map(|b| b.path.clone()),
            repos,
        }
    }

    /// Whether the gate refuses the selection (CENV-AREQ5): it does not fit
    /// the tier with the spec's 10% headroom.
    pub fn refused(&self) -> bool {
        matches!(self.verdict, Verdict::DoesNotFit | Verdict::FitsWithTuning)
    }

    /// Whether the selection is applied with a warning (partly measured or
    /// unmeasured).
    pub fn warns(&self) -> bool {
        matches!(self.verdict, Verdict::Incomplete | Verdict::Unmeasured)
    }

    fn tier_label(&self) -> String {
        format!(
            "{} ({} vCPU, {} GiB RAM, {} GiB disk)",
            self.tier.name, self.tier.vcpu, self.tier.ram_gib, self.tier.disk_gib
        )
    }

    /// Why the gate refuses: each resource with the measured need and the
    /// tier's figure. `None` unless [`Self::refused`].
    pub fn refusal(&self) -> Option<String> {
        if !self.refused() {
            return None;
        }
        let worst = self.repos.iter().filter(|r| r.verdict == self.verdict);
        let mut parts = Vec::new();
        for r in worst {
            for s in &r.shortfalls {
                let figure = if s.over_capacity {
                    format!(
                        "{} needs {} ({} bytes) but the tier has {} ({} bytes)",
                        s.resource.as_str(),
                        gib(s.measured),
                        s.measured,
                        gib(s.capacity),
                        s.capacity
                    )
                } else {
                    format!(
                        "{} needs {} ({} bytes), over {} ({} bytes), the tier's {} less the 10% headroom",
                        s.resource.as_str(),
                        gib(s.measured),
                        s.measured,
                        gib(s.limit),
                        s.limit,
                        gib(s.capacity)
                    )
                };
                parts.push(format!("{}: {figure}", repo_label(r)));
            }
        }
        Some(format!(
            "selection {:?} does not fit {}: {}; pass --allow-unfit to apply it anyway",
            self.selector,
            self.tier_label(),
            parts.join("; ")
        ))
    }

    /// The warning for a partly measured or unmeasured selection. `None`
    /// unless [`Self::warns`].
    pub fn warning(&self) -> Option<String> {
        match self.verdict {
            Verdict::Unmeasured => Some(match &self.baseline {
                None => format!(
                    "selection {:?} is unmeasured: no fit baseline was found (--baseline, ${BASELINE_ENV}, or reprobuild-pm/Measurements/*{BASELINE_FILE_SUFFIX}); its fit on {} is unknown",
                    self.selector,
                    self.tier_label()
                ),
                Some(path) => format!(
                    "selection {:?} is unmeasured: {} has no repository or project of that name; its fit on {} is unknown",
                    self.selector,
                    path.display(),
                    self.tier_label()
                ),
            }),
            Verdict::Incomplete => {
                let missing: Vec<String> = self
                    .repos
                    .iter()
                    .filter(|r| r.verdict == Verdict::Incomplete)
                    .map(|r| {
                        let mut unknown = Vec::new();
                        if r.disk.need.is_none() {
                            unknown.push("the build's disk");
                        }
                        if r.memory.need.is_none() {
                            unknown.push("the build and test RAM");
                        }
                        format!("{} ({} not measured)", repo_label(r), unknown.join(" and "))
                    })
                    .collect();
                Some(format!(
                    "selection {:?} is only partly measured on {}: {}; what is measured fits",
                    self.selector,
                    self.tier_label(),
                    missing.join("; ")
                ))
            }
            _ => None,
        }
    }
}

fn repo_label(r: &FitResult) -> String {
    if r.scope.is_empty() {
        r.repo.clone()
    } else {
        format!("{}:{}", r.scope, r.repo)
    }
}

/// The tier a command checks `service` against: `explicit` (`--tier`) when it
/// belongs to `service`, else the service's default tier.
pub fn tier_for(service: ServiceId, explicit: Option<&'static Tier>) -> &'static Tier {
    explicit
        .filter(|t| t.service == service)
        .unwrap_or_else(|| default_tier(service))
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 1 << 30;

    fn repo(figures: Figures, tests_ran: Option<bool>) -> BaselineRepo {
        BaselineRepo {
            repo: "r".into(),
            scope: "ws".into(),
            commit: "abcdef0".into(),
            projects: vec!["p".into()],
            figures,
            tests_ran,
        }
    }

    fn full(steady: u64, test_peak: u64) -> Figures {
        Figures {
            disk_steady: Some(steady),
            test_peak: Some(test_peak),
            ..Figures::default()
        }
    }

    #[test]
    fn every_service_has_a_default_tier_and_the_tiers_mirror_fit_mjs() {
        for service in ServiceId::ALL {
            assert_eq!(default_tier(service).service, service);
        }
        assert_eq!(default_tier(ServiceId::Codex).id, "codex-plus");
        let ids: Vec<_> = TIERS.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            [
                "codex-plus",
                "copilot-default",
                "antigravity-ultra",
                "claude-code-web",
                "codex-pro",
                "cursor-cloud"
            ]
        );
        assert_eq!(
            tier_for(ServiceId::Codex, tier("codex-pro")).id,
            "codex-pro"
        );
        assert_eq!(
            tier_for(ServiceId::Claude, tier("codex-pro")).id,
            "claude-code-web"
        );
    }

    #[test]
    fn verdict_boundaries_follow_capacity_and_headroom() {
        let t = tier("codex-plus").unwrap(); // 8 GiB disk, 8 GiB RAM
        let at_cap = fit_for(&repo(full(8 * G, G), None), t, 10.0);
        assert_eq!(
            at_cap.verdict,
            Verdict::FitsWithTuning,
            "equal to capacity is within it"
        );
        let over = fit_for(&repo(full(8 * G + 1, G), None), t, 10.0);
        assert_eq!(over.verdict, Verdict::DoesNotFit);
        assert_eq!(over.shortfalls[0].resource, Resource::Disk);
        assert_eq!(over.shortfalls[0].measured, 8 * G + 1);
        assert_eq!(over.shortfalls[0].capacity, 8 * G);
        // 90% of 8 GiB is the most that fits outright.
        let limit = (8.0 * GIB * 0.9) as u64;
        assert_eq!(
            fit_for(&repo(full(limit, G), None), t, 10.0).verdict,
            Verdict::Fits
        );
        assert_eq!(
            fit_for(&repo(full(limit + 1, G), None), t, 10.0).verdict,
            Verdict::FitsWithTuning
        );
        let ram = fit_for(&repo(full(G, 9 * G), None), t, 10.0);
        assert_eq!(ram.verdict, Verdict::DoesNotFit);
        assert_eq!(ram.shortfalls.len(), 1);
        assert_eq!(ram.shortfalls[0].resource, Resource::Ram);
    }

    #[test]
    fn unknown_needs_are_incomplete_or_unmeasured() {
        let t = tier("claude-code-web").unwrap();
        assert_eq!(
            fit_for(&repo(Figures::default(), None), t, 10.0).verdict,
            Verdict::Unmeasured
        );
        let tests_did_not_run = fit_for(&repo(full(G, G), Some(false)), t, 10.0);
        assert_eq!(tests_did_not_run.verdict, Verdict::Incomplete);
        let bundle_only = Figures {
            nix_unpacked: Some(G),
            ..Figures::default()
        };
        assert_eq!(
            fit_for(&repo(bundle_only, None), t, 10.0).verdict,
            Verdict::Incomplete
        );
        // A lower bound over capacity is refused even when incomplete.
        let huge_bundle = Figures {
            nix_unpacked: Some(31 * G),
            ..Figures::default()
        };
        assert_eq!(
            fit_for(&repo(huge_bundle, None), t, 10.0).verdict,
            Verdict::DoesNotFit
        );
    }

    #[test]
    fn baseline_rejects_other_documents_and_skips_bad_entries() {
        let p = Path::new("b.json");
        assert!(matches!(
            Baseline::parse("{}", p),
            Err(BaselineError::Invalid { .. })
        ));
        assert!(matches!(
            Baseline::parse("not json", p),
            Err(BaselineError::Invalid { .. })
        ));
        let doc = format!(
            r#"{{"schema":"{BASELINE_SCHEMA}","repos":[{{"repo":"bad name!","restore_peak_storage":1}},
               {{"repo":"empty","head":"abcdef0"}},{{"repo":"badcommit","head":"xyz","steady_storage":5}},
               {{"repo":"ok","head":"ABCDEF0","workspace":"/w/main","restore_peak_storage":-1,"steady_storage":5}}]}}"#
        );
        let b = Baseline::parse(&doc, p).unwrap();
        assert_eq!(b.repos.len(), 1);
        assert_eq!(b.repos[0].scope, "main");
        assert_eq!(b.repos[0].commit, "abcdef0");
        assert_eq!(
            b.repos[0].figures.restore_peak, None,
            "a negative figure is dropped"
        );
    }

    #[test]
    fn refusal_names_the_resource_and_both_figures() {
        let b = Baseline {
            path: "b.json".into(),
            repos: vec![repo(full(21 * G, G), None)],
        };
        let a = Assessment::new("r", tier("codex-plus").unwrap(), Some(&b));
        assert!(a.refused());
        let msg = a.refusal().unwrap();
        assert!(msg.contains("disk needs 21.00 GiB"), "{msg}");
        assert!(msg.contains("the tier has 8.00 GiB"), "{msg}");
        assert!(
            msg.contains(&(21 * G).to_string()) && msg.contains(&(8 * G).to_string()),
            "{msg}"
        );
        assert!(a.warning().is_none());
        let none = Assessment::new("r", tier("codex-plus").unwrap(), None);
        assert!(!none.refused() && none.warns());
        assert!(none.warning().unwrap().contains("no fit baseline was found"));
    }
}
