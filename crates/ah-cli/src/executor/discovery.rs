// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah executor list` / `ah executor show` — fleet discovery for an agent
//! caller, and the capability gate every command that names an executor runs.
//!
//! The server side of this existed before agentic-UX M9 and the client side
//! did not: `/api/v1/executors` was routed and `ah executor` offered
//! `provision` and `enroll`, so an agent could be *given* a fleet and had no
//! way to find out what was in it. That is the same
//! CLI-plumbing-over-existing-endpoints gap `specs/Auto-Daemonization.md`
//! § "Implementation gap" describes for launches.
//!
//! ## Three answers, not two
//!
//! A discovery command has to distinguish three outcomes, and the first two
//! are the ones this campaign confused:
//!
//! 1. **The fleet is empty.** Remedy: enroll a machine.
//! 2. **You may not enumerate the fleet.** Remedy: obtain membership. The
//!    list is empty for a reason that has nothing to do with how many
//!    executors exist.
//! 3. **Here they are.** Each row says whether *you* may use it, because an
//!    executor can be visible and not usable.
//!
//! The distinction is carried by the server
//! ([`ah_rest_api_contract::FleetEntitlement`]); this module only has to
//! read it and say different things. It could not invent it: an empty list
//! and a forbidden list are the same bytes.

use ah_executor_features::manifest::{
    RequestedCapabilities, UnmetRequirement, match_projected_requirements,
};
use ah_rest_api_contract::{
    Executor, ExecutorEntitlementDenial, ExecutorInventory, FleetEntitlement,
};
use anyhow::{Result, bail};
use clap::Args;

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout_line};

/// The placement label a `--executor <id>` target rides to the server.
///
/// The hosted task path already reads this key
/// (`ah_rest_server::handlers::tasks::requested_hosted_executor_id`), and
/// refuses a task whose named executor is not active for the tenant *before*
/// a task row or session is created. So M9's `--executor` is plumbing over an
/// honoured mechanism rather than a new one, and the CLI gate below is the
/// *earlier*, capability-aware half of the same refusal.
pub const EXECUTOR_PLACEMENT_LABEL: &str = "agentHarbor.executorId";

/// Parse `--requires` values into the task's `requires`
/// (`specs/Self-Hosted-Fleet.md` §3.4).
///
/// Each value is `<feature>` or `<feature>@<semver requirement>`
/// (`os.linux`, `gpu.cuda@>=12`). The feature name must be a valid
/// `<group>.<name>` catalog name; a non-canonical one is accepted, exactly as
/// the server accepts an executor advertising one. The value is parsed through
/// the same permissive wire form the REST contract accepts
/// (`{"feature": …, "versionReq": …}`), so the CLI cannot accept a requirement
/// the server would read differently. Refused values name the flag and the
/// value, before anything is sent.
pub fn parse_required_features(
    values: &[String],
) -> Result<Vec<ah_domain_types::executor_features::RequiredFeature>> {
    values
        .iter()
        .map(|value| {
            let value = value.trim();
            let (name, version_req) = match value.split_once('@') {
                Some((name, req)) => (name.trim(), Some(req.trim())),
                None => (value, None),
            };
            let mut wire = serde_json::json!({ "feature": name });
            if let Some(req) = version_req {
                wire["versionReq"] = serde_json::Value::String(req.to_string());
            }
            serde_json::from_value(wire).map_err(|err| {
                anyhow::anyhow!(
                    "--requires '{value}' is not a feature requirement ({err}); expected \
                     <group>.<name>[@<semver requirement>], e.g. os.linux or gpu.cuda@>=12"
                )
            })
        })
        .collect()
}

/// The page size `show` and the capability gate request.
///
/// Both need "the whole visible fleet" rather than a page of it, and the
/// server clamps `perPage` to 200, so this is the largest honest request. A
/// fleet larger than this is paged by `ah executor list --page`, and the gate
/// says so rather than silently gating against a prefix — see
/// [`find_executor`].
const WHOLE_FLEET_PER_PAGE: u32 = 200;

/// Arguments for `ah executor list`.
#[derive(Debug, Clone, Args)]
pub struct ExecutorListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Page of the fleet to report (1-based).
    #[arg(long, default_value_t = 1)]
    pub page: u32,
    /// Executors per page (the server clamps this to 200).
    #[arg(long = "per-page", default_value_t = WHOLE_FLEET_PER_PAGE)]
    pub per_page: u32,
    /// Only executors whose advertised operating system is this one.
    #[arg(long, value_name = "OS")]
    pub os: Option<String>,
    /// Only executors advertising this snapshot provider (`zfs`, `btrfs`, …).
    #[arg(long = "snapshot-provider", value_name = "NAME")]
    pub snapshot_provider: Option<String>,
    /// Only executors this caller is entitled to use.
    #[arg(long)]
    pub entitled: bool,
}

/// Arguments for `ah executor show <id>`.
#[derive(Debug, Clone, Args)]
pub struct ExecutorShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The executor id, as `ah executor list` reports it.
    pub executor_id: String,
}

/// Fetch the fleet as the server describes it.
async fn fetch_inventory(
    rest: &RestTargetArgs,
    config: &Config,
    page: u32,
    per_page: u32,
) -> Result<ExecutorInventory> {
    let target = rest.client_or_observe_local_daemon(config).await?;
    Ok(target.rest_client().list_executor_inventory(Some(page), Some(per_page)).await?)
}

/// The human sentence for a fleet-level refusal.
///
/// A function rather than an inline `format!` at each of the three sites that
/// need it (`list`, `show`, the gate), because the whole point of the
/// distinction is that the reader is sent to the right remedy, and three
/// hand-written wordings is three chances to send them to the wrong one.
#[must_use]
pub fn fleet_entitlement_message(entitlement: &FleetEntitlement) -> Option<String> {
    match entitlement {
        FleetEntitlement::Entitled => None,
        FleetEntitlement::NotEntitled {
            missing_entitlement,
            role: Some(role),
        } => Some(format!(
            "you are not entitled to see this fleet's executors: your role '{role}' does not \
             grant '{missing_entitlement}'. This says NOTHING about how many executors exist. \
             Ask an organization owner for a role that grants it."
        )),
        FleetEntitlement::NotEntitled {
            missing_entitlement,
            role: None,
        } => Some(format!(
            "you are not entitled to see this fleet's executors: this credential carries no \
             organization membership, so it grants no '{missing_entitlement}'. This says NOTHING \
             about how many executors exist. Sign in as a member of the organization, or ask to \
             be invited to it."
        )),
    }
}

/// The sentence for an entitled caller whose fleet is empty.
///
/// Deliberately *not* interchangeable with the refusal above: the remedy is
/// the opposite one.
#[must_use]
pub fn empty_fleet_message() -> String {
    "no executors: this fleet has none enrolled. You are entitled to see them, so this is the \
     whole fleet and not a filtered view. Enroll a machine with `ah login --bootstrap-token-file` on it, or \
     `ah executor provision --host <user@host> --enroll`."
        .to_string()
}

/// Does this executor pass the caller's `list` filters?
fn matches_filters(executor: &Executor, args: &ExecutorListArgs) -> bool {
    if let Some(os) = args.os.as_deref() {
        // An executor whose OS the server does not know does not match an OS
        // filter. Absent is not a wildcard: a caller that asked for Linux and
        // got a machine of unknown platform would be back to guessing.
        if executor.capabilities.os.as_deref() != Some(&os.to_lowercase()) {
            return false;
        }
    }
    if let Some(provider) = args.snapshot_provider.as_deref() {
        let provider = provider.to_lowercase();
        if !executor.capabilities.snapshot_providers.contains(&provider) {
            return false;
        }
    }
    if args.entitled && !executor.capabilities.entitled {
        return false;
    }
    true
}

/// A one-line human rendering of an executor's capabilities.
fn render_executor(executor: &Executor) -> String {
    let capabilities = &executor.capabilities;
    let unknown = "unknown".to_string();
    let providers = if capabilities.snapshot_providers.is_empty() {
        "none advertised".to_string()
    } else {
        capabilities.snapshot_providers.join(",")
    };
    let entitlement = match (capabilities.entitled, capabilities.entitlement_reason) {
        (true, _) => "usable".to_string(),
        (false, Some(reason)) => format!("not usable ({})", denial_token(reason)),
        (false, None) => "not usable".to_string(),
    };
    format!(
        "{}\t{}/{}\tsnapshots={}\tsandbox={}\t{}\t{}",
        executor.id,
        capabilities.os.as_ref().unwrap_or(&unknown),
        capabilities.arch.as_ref().unwrap_or(&unknown),
        providers,
        capabilities.sandbox_profiles.join(","),
        entitlement,
        session_root_label(&executor.session_root),
    )
}

/// The `session-root=` column: whether the account the executor runs agent
/// sessions as can become root (Executor-Enrollment §3.1.1), and how. An
/// informational label: it changes nothing about where work is placed.
fn session_root_label(
    report: &ah_domain_types::executor_features::session_root::SessionRootReport,
) -> String {
    match report.via.as_deref() {
        Some(via) => format!("session-root={}({via})", report.access.as_str()),
        None => format!("session-root={}", report.access.as_str()),
    }
}

/// The stable token for a per-executor denial, as the wire spells it.
#[must_use]
pub fn denial_token(denial: ExecutorEntitlementDenial) -> &'static str {
    match denial {
        ExecutorEntitlementDenial::NoFleetEntitlement => "no-fleet-entitlement",
        ExecutorEntitlementDenial::OtherOrganization => "other-organization",
        ExecutorEntitlementDenial::OwnedByAnotherPrincipal => "owned-by-another-principal",
    }
}

/// Why this executor may not be used, as a sentence with a remedy.
#[must_use]
pub fn denial_message(executor_id: &str, denial: ExecutorEntitlementDenial) -> String {
    match denial {
        ExecutorEntitlementDenial::NoFleetEntitlement => format!(
            "executor '{executor_id}' is not usable: this credential carries no entitlement to \
             this fleet at all"
        ),
        ExecutorEntitlementDenial::OtherOrganization => {
            format!("executor '{executor_id}' is not usable: it belongs to another organization")
        }
        ExecutorEntitlementDenial::OwnedByAnotherPrincipal => format!(
            "executor '{executor_id}' is not usable: it is another principal's self-enrolled \
             machine. Its owner can widen it to a team you belong to"
        ),
    }
}

impl ExecutorListArgs {
    /// `ah executor list`.
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        let inventory = fetch_inventory(&self.rest, config, self.page, self.per_page).await?;
        let filtered: Vec<Executor> = inventory
            .items
            .iter()
            .filter(|executor| matches_filters(executor, &self))
            .cloned()
            .collect();

        if json {
            // The entitlement verdict is a FIELD and not a message, so an
            // agent branches on it rather than matching prose. `total` is the
            // fleet before this command's filters, and `count` after them, so
            // a caller can tell "nothing matched my filter" from "nothing is
            // there" without running the command twice.
            return print_json(&serde_json::json!({
                "executors": filtered,
                "count": filtered.len(),
                "total": inventory.total,
                "page": inventory.page,
                "perPage": inventory.per_page,
                "entitlement": inventory.entitlement,
            }));
        }

        if let Some(message) = fleet_entitlement_message(&inventory.entitlement) {
            write_stdout_line(message)?;
            return Ok(());
        }
        if inventory.total == 0 {
            write_stdout_line(empty_fleet_message())?;
            return Ok(());
        }
        if filtered.is_empty() {
            write_stdout_line(format!(
                "no executor matched: {} in the fleet, none matching this command's filters",
                inventory.total
            ))?;
            return Ok(());
        }
        for executor in &filtered {
            write_stdout_line(render_executor(executor))?;
        }
        Ok(())
    }
}

impl ExecutorShowArgs {
    /// `ah executor show <id>`.
    ///
    /// Reads the same inventory `list` reads rather than a per-executor route,
    /// so the entitlement verdict and the capability projection a caller sees
    /// from `show` are the ones it would have seen from `list`. The existing
    /// `GET /api/v1/executors/{id}` answers a different question (the raw
    /// §6.8 feature rows, with no entitlement) and would have given `show`
    /// its own, second, answer — and a *wrong* one in the common case:
    /// `get_executor_detail` answers 404 when an executor advertises no
    /// features, and no production executor advertises any today
    /// (`issues/2026-10-02-executors-send-no-features-heartbeats-or-reannounce-replies.org`),
    /// so `show` built on it would have reported every real executor as
    /// unknown.
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        let inventory = fetch_inventory(&self.rest, config, 1, WHOLE_FLEET_PER_PAGE).await?;
        match find_executor(&inventory, &self.executor_id) {
            Ok(executor) => {
                if json {
                    print_json(executor)
                } else {
                    write_stdout_line(render_executor(executor))
                }
            }
            Err(error) => {
                if json {
                    // A machine caller gets the verdict as data even on the
                    // failing path, because this is exactly where it has to
                    // decide between two different remedies.
                    print_json(&serde_json::json!({
                        "error": error.to_string(),
                        "entitlement": inventory.entitlement,
                    }))?;
                }
                Err(error)
            }
        }
    }
}

/// Find a named executor in an inventory, or say which of the three things
/// went wrong.
///
/// Shared by `show` and by the capability gate, so "that executor is not
/// there" is one sentence with one explanation of why.
pub fn find_executor<'a>(
    inventory: &'a ExecutorInventory,
    executor_id: &str,
) -> Result<&'a Executor> {
    if let Some(message) = fleet_entitlement_message(&inventory.entitlement) {
        bail!("{message}");
    }
    if let Some(executor) = inventory.items.iter().find(|item| item.id == executor_id) {
        return Ok(executor);
    }
    if inventory.total == 0 {
        bail!(
            "unknown executor '{executor_id}': {}",
            empty_fleet_message()
        );
    }
    let visible: Vec<&str> = inventory.items.iter().map(|item| item.id.as_str()).collect();
    if inventory.total > visible.len() {
        // Honest about the window: the id may exist on a page this command
        // did not read, and reporting "unknown" would be a lie.
        bail!(
            "executor '{executor_id}' is not on the first {} of {} executors; \
             page through them with `ah executor list --page`",
            visible.len(),
            inventory.total
        );
    }
    bail!(
        "unknown executor '{executor_id}'; this fleet's executors are: {}",
        visible.join(", ")
    )
}

/// Resolve an `--executor <id>` target and refuse it **before** the caller's
/// command provisions anything.
///
/// Four refusals, in this order, because each is cheaper than the next and
/// each sends the reader somewhere different:
///
/// 1. The caller may not enumerate the fleet.
/// 2. The fleet is empty, or the id is not in it.
/// 3. The executor is visible and this caller may not use it.
/// 4. The executor cannot satisfy what the caller is about to ask for, and
///    the refusal **names the unmet requirement**. A `cow-overlay` request
///    against an executor with no ZFS provider is the worked example: this
///    campaign met it as "packaged daemon cannot serve cow-overlay", after
///    the workspace had already been built and torn down.
pub async fn resolve_executor_target(
    rest: &RestTargetArgs,
    config: &Config,
    executor_id: &str,
    requested: &RequestedCapabilities,
) -> Result<Executor> {
    let inventory = fetch_inventory(rest, config, 1, WHOLE_FLEET_PER_PAGE).await?;
    let executor = find_executor(&inventory, executor_id)?.clone();
    if let Some(denial) = executor.capabilities.entitlement_reason {
        bail!("{}", denial_message(executor_id, denial));
    }
    if !executor.capabilities.entitled {
        bail!(
            "executor '{executor_id}' is not usable by this caller, and the server gave no reason"
        );
    }
    let unmet = match_projected_requirements(
        executor.capabilities.os.as_deref(),
        &executor.capabilities.snapshot_providers,
        &executor.capabilities.sandbox_profiles,
        requested,
    );
    if !unmet.is_empty() {
        bail!("{}", unmet_requirements_message(executor_id, &unmet));
    }
    Ok(executor)
}

/// The refusal text for an executor that cannot do what was asked.
#[must_use]
pub fn unmet_requirements_message(executor_id: &str, unmet: &[UnmetRequirement]) -> String {
    let mut message = format!(
        "executor '{executor_id}' cannot satisfy {} requirement(s) of this request, so nothing \
         was provisioned:",
        unmet.len()
    );
    for requirement in unmet {
        message.push_str(&format!("\n  - {}", requirement.describe()));
    }
    message.push_str(
        "\nRun `ah executor list --json` to pick an executor that advertises what you need.",
    );
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::ExecutorCapabilities;

    fn executor(id: &str, capabilities: ExecutorCapabilities) -> Executor {
        Executor {
            id: id.to_string(),
            os: capabilities.os.clone().unwrap_or_else(|| "unknown".to_string()),
            arch: capabilities.arch.clone().unwrap_or_else(|| "unknown".to_string()),
            snapshot_capabilities: vec![],
            health: "healthy".to_string(),
            overlay: None,
            org_id: None,
            source: None,
            capabilities,
            session_root: Default::default(),
        }
    }

    /// K2a: the listing says whether each executor's session account can
    /// become root, and an executor that does not report it reads unknown.
    #[test]
    #[serial_test::parallel(env)]
    fn test_render_executor_reports_the_session_root_label() {
        use ah_domain_types::executor_features::session_root::{
            SessionRootAccess, SessionRootReport,
        };
        let capabilities = || ExecutorCapabilities {
            os: Some("linux".to_string()),
            arch: None,
            snapshot_providers: Vec::new(),
            sandbox_profiles: Vec::new(),
            entitled: true,
            entitlement_reason: None,
        };
        let mut reported = executor("exec-root", capabilities());
        reported.session_root = SessionRootReport {
            access: SessionRootAccess::Yes,
            account: Some("agent".to_string()),
            via: Some("sudo".to_string()),
            detail: None,
        };
        let line = render_executor(&reported);
        assert!(line.ends_with("\tsession-root=yes(sudo)"), "{line}");
        let line = render_executor(&executor("exec-old", capabilities()));
        assert!(line.ends_with("\tsession-root=unknown"), "{line}");
    }

    /// Self-Hosted-Fleet M4: `--requires` accepts a catalog name with an
    /// optional version requirement, and refuses anything else by value.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_required_features_accepts_names_and_version_requirements() {
        let parsed =
            parse_required_features(&["os.linux".to_string(), " gpu.cuda@>=12.0 ".to_string()])
                .expect("valid requirements");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name.as_str(), "os.linux");
        assert_eq!(parsed[0].version_req.to_string(), "*");
        assert_eq!(parsed[1].name.as_str(), "gpu.cuda");
        assert_eq!(parsed[1].version_req.to_string(), ">=12.0");
        assert!(parse_required_features(&[]).expect("empty").is_empty());

        for bad in ["linux", "os.", "os.linux@not-a-version", ""] {
            let err = parse_required_features(&[bad.to_string()])
                .expect_err("an invalid requirement is refused")
                .to_string();
            assert!(err.contains(&format!("--requires '{bad}'")), "{err}");
        }
    }

    fn linux_zfs() -> ExecutorCapabilities {
        ExecutorCapabilities {
            os: Some("linux".to_string()),
            arch: Some("x86_64".to_string()),
            snapshot_providers: vec!["git".to_string(), "zfs".to_string()],
            sandbox_profiles: vec!["disabled".to_string(), "local".to_string()],
            entitled: true,
            entitlement_reason: None,
        }
    }

    fn inventory(items: Vec<Executor>, entitlement: FleetEntitlement) -> ExecutorInventory {
        let total = items.len();
        ExecutorInventory {
            items,
            total,
            page: 1,
            per_page: WHOLE_FLEET_PER_PAGE,
            entitlement,
        }
    }

    /// An empty fleet and an unentitled caller reach DIFFERENT sentences from
    /// `find_executor`, and neither sentence can be mistaken for the other.
    ///
    /// The CLI-boundary cell in
    /// `crates/ah-cli/tests/executor_discovery.rs` drives the real binary;
    /// this pins the two wordings themselves, which is where the remedy lives.
    #[test]
    #[serial_test::parallel(env)]
    fn the_two_empty_answers_have_different_remedies() {
        let empty = inventory(Vec::new(), FleetEntitlement::Entitled);
        let empty_error = find_executor(&empty, "exec-1").unwrap_err().to_string();
        let forbidden = inventory(
            Vec::new(),
            FleetEntitlement::NotEntitled {
                missing_entitlement: "org.view".to_string(),
                role: Some("billing_admin".to_string()),
            },
        );
        let forbidden_error = find_executor(&forbidden, "exec-1").unwrap_err().to_string();

        assert!(
            empty_error.contains("has none enrolled")
                && empty_error.contains("ah login --bootstrap-token-file"),
            "an empty fleet must send the reader to enrollment: {empty_error}"
        );
        assert!(
            forbidden_error.contains("not entitled")
                && forbidden_error.contains("billing_admin")
                && forbidden_error.contains("NOTHING about how many executors exist"),
            "a refusal must name the role and disclaim the count: {forbidden_error}"
        );
        assert!(
            !forbidden_error.contains("ah login --bootstrap-token-file"),
            "a refusal must NOT send the reader to enrollment: {forbidden_error}"
        );
        assert!(
            !empty_error.contains("not entitled"),
            "an empty fleet must not read as a refusal: {empty_error}"
        );
    }

    /// An unknown id in a non-empty fleet lists the ids that do exist, and an
    /// id missing from a PAGED view says so instead of claiming it is unknown.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_id_is_reported_against_what_is_visible() {
        let one = inventory(
            vec![executor("exec-linux", linux_zfs())],
            FleetEntitlement::Entitled,
        );
        let error = find_executor(&one, "exec-mac").unwrap_err().to_string();
        assert!(
            error.contains("unknown executor 'exec-mac'") && error.contains("exec-linux"),
            "the refusal must name the id asked for and the ids available: {error}"
        );

        let mut paged = one.clone();
        paged.total = 500;
        let error = find_executor(&paged, "exec-mac").unwrap_err().to_string();
        assert!(
            error.contains("not on the first 1 of 500") && !error.contains("unknown executor"),
            "a paged window must not be reported as the whole fleet: {error}"
        );

        assert_eq!(
            find_executor(&one, "exec-linux").expect("present").id,
            "exec-linux"
        );
    }

    /// The `list` filters match against the projection's fields, and an
    /// executor whose OS the server does not know is not a wildcard.
    #[test]
    #[serial_test::parallel(env)]
    fn the_list_filters_read_the_projection() {
        let args = |os: Option<&str>, provider: Option<&str>, entitled: bool| ExecutorListArgs {
            rest: RestTargetArgs::default(),
            page: 1,
            per_page: WHOLE_FLEET_PER_PAGE,
            os: os.map(str::to_string),
            snapshot_provider: provider.map(str::to_string),
            entitled,
        };
        let linux = executor("exec-linux", linux_zfs());
        let unknown_os = executor(
            "exec-gateway",
            ExecutorCapabilities {
                os: None,
                arch: None,
                snapshot_providers: Vec::new(),
                sandbox_profiles: vec!["disabled".to_string()],
                entitled: false,
                entitlement_reason: Some(ExecutorEntitlementDenial::OwnedByAnotherPrincipal),
            },
        );

        assert!(matches_filters(&linux, &args(None, None, false)));
        assert!(matches_filters(&linux, &args(Some("Linux"), None, false)));
        assert!(matches_filters(&linux, &args(None, Some("ZFS"), false)));
        assert!(!matches_filters(&linux, &args(None, Some("btrfs"), false)));
        assert!(matches_filters(&linux, &args(None, None, true)));

        assert!(matches_filters(&unknown_os, &args(None, None, false)));
        assert!(
            !matches_filters(&unknown_os, &args(Some("linux"), None, false)),
            "an executor of unknown platform must not satisfy an OS filter"
        );
        assert!(
            !matches_filters(&unknown_os, &args(None, None, true)),
            "--entitled must drop an executor this caller may not use"
        );
    }
}
