// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah scheduled-task ...` REST subcommands (Milestone S.8).
//!
//! Thin REST wrappers around the `/api/v1/scheduled-tasks` surface
//! shipped in S.2 / S.5 / S.6.  Each subcommand maps 1:1 to a REST
//! endpoint; the command line surface is documented in
//! `specs/CLI.md` §"Scheduled Tasks".

use ah_domain_types::scheduled_task::{ScheduleSpec, ScheduleTrigger};
use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json_value};

/// Top-level `ah scheduled-task` command group.
#[derive(Args)]
pub struct ScheduledTaskArgs {
    #[command(subcommand)]
    pub subcommand: ScheduledTaskCommands,
}

#[derive(Subcommand)]
pub enum ScheduledTaskCommands {
    /// List scheduled tasks for the configured tenant.
    List(ListArgs),
    /// Show a single scheduled task by id.
    Show(IdArgs),
    /// Pause a scheduled task (no further fires until resumed).
    Pause(IdArgs),
    /// Resume a paused scheduled task (recomputes next_fire_at).
    Resume(IdArgs),
    /// Fire a scheduled task immediately, regardless of schedule.
    Trigger(TriggerArgs),
    /// Soft-delete a scheduled task (status = Disabled).
    Delete(IdArgs),
    /// List run history for a scheduled task.
    Runs(RunsArgs),
    /// Cancel an in-flight scheduled-task run.
    CancelRun(CancelRunArgs),
    /// Preview the next N fires for a candidate schedule expression
    /// (calls `validate-schedule`).
    ValidateSchedule(ValidateScheduleArgs),
}

#[derive(Args)]
pub struct ListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Include soft-deleted (status = Disabled) tasks.
    #[arg(long = "include-disabled")]
    pub include_disabled: bool,
    /// Filter: only paused (true) / only enabled (false).
    #[arg(long = "paused")]
    pub paused: Option<bool>,
    /// Include practice-owned tasks reconciliation retired.
    #[arg(long = "include-retired")]
    pub include_retired: bool,
}

#[derive(Args)]
pub struct IdArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Scheduled task id.
    pub id: String,
}

#[derive(Args)]
pub struct TriggerArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Scheduled task id.
    pub id: String,
    /// One-off prompt that replaces the stored task spec's `prompt`
    /// for this single dispatch.
    #[arg(long = "override-prompt", value_name = "TEXT")]
    pub override_prompt: Option<String>,
    /// Per-trigger label overrides; comma-separated.
    #[arg(long = "labels", value_name = "k=v,k=v")]
    pub labels: Vec<String>,
}

#[derive(Args)]
pub struct RunsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Scheduled task id.
    pub id: String,
    /// Maximum number of runs to return (REST caps at 500).
    #[arg(long = "limit", value_name = "N")]
    pub limit: Option<u32>,
    /// Filter by run state (Pending | Provisioning | Running | Succeeded
    /// | Failed | Cancelled | Skipped | Replaced).
    #[arg(long = "state", value_name = "STATE")]
    pub state: Option<String>,
    /// Filter to runs whose created_at >= since (RFC3339).
    #[arg(long = "since", value_name = "RFC3339")]
    pub since: Option<String>,
}

#[derive(Args)]
pub struct CancelRunArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Scheduled task id.
    pub id: String,
    /// Scheduled task run id.
    pub run_id: String,
}

#[derive(Args)]
pub struct ValidateScheduleArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Cron expression (5-field POSIX cron + `@yearly`, `@daily`, …).
    /// Mutually exclusive with --interval-secs / --rrule.
    #[arg(long = "cron", value_name = "EXPR", group = "trigger")]
    pub cron: Option<String>,
    /// ISO 8601 interval in seconds (e.g. 3600).
    #[arg(long = "interval-secs", value_name = "SECS", group = "trigger")]
    pub interval_secs: Option<u64>,
    /// RFC 5545 RRULE subset.
    #[arg(long = "rrule", value_name = "RULE", group = "trigger")]
    pub rrule: Option<String>,
    /// One-shot instant, RFC 3339 with an explicit offset
    /// (`2026-12-01T09:00:00+01:00`).
    #[arg(long = "at", value_name = "INSTANT", group = "trigger")]
    pub at: Option<String>,
    /// Timezone for cron / rrule resolution (IANA name).
    #[arg(long = "timezone", value_name = "TZ", default_value = "UTC")]
    pub timezone: String,
    /// Random jitter applied per fire (seconds).
    #[arg(long = "jitter", value_name = "SECS", default_value_t = 0)]
    pub jitter: u32,
    /// Number of preview fires.  Capped at 100 by the parser.
    #[arg(long = "count", value_name = "N", default_value_t = 5)]
    pub count: u32,
}

/// Wire-shape `--concurrency` for `ah task --schedule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConcurrencyOpt {
    Allow,
    Forbid,
    Replace,
}

impl ConcurrencyOpt {
    pub fn as_wire(self) -> &'static str {
        match self {
            ConcurrencyOpt::Allow => "Allow",
            ConcurrencyOpt::Forbid => "Forbid",
            ConcurrencyOpt::Replace => "Replace",
        }
    }
}

// ---------------------------------------------------------------------
// Public helpers used by `ah task --schedule`
// ---------------------------------------------------------------------

/// Construct the `schedule` JSON object the REST `POST
/// /api/v1/scheduled-tasks` body expects.  `spec` is the user-provided
/// trigger:
///
///   * 5-field cron expression
///   * `every:<SECS>` → Interval trigger
///   * `rrule:<RULE>` → RRule trigger
///   * `at:<RFC3339>` → one-shot trigger, e.g. `at:2026-12-01T09:00:00+01:00`
///     (the offset is required: an instant never depends on a zone the
///     caller did not state)
///
/// Returns the wire-shape JSON object, serialized from the typed
/// [`ScheduleSpec`] the server deserializes, so the trigger's `kind` tag
/// cannot drift from the server's (issue
/// `2026-10-11-the-cli-sends-rrule-schedules-under-a-tag-the-server-rejects`:
/// a hand-written `"rrule"` was refused, the server's tag is `"r_rule"`).
/// This is kept in a dedicated helper so the integration test can call it
/// without the REST round-trip.
pub fn schedule_spec_from_cli(spec: &str, timezone: &str, jitter_secs: u32) -> Result<Value> {
    let trigger = if let Some(rest) = spec.strip_prefix("every:") {
        let every_secs: u64 = rest
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid interval seconds in --schedule every:{rest}"))?;
        ScheduleTrigger::Interval {
            every_secs,
            anchor_at: None,
        }
    } else if let Some(rest) = spec.strip_prefix("rrule:") {
        ScheduleTrigger::RRule {
            rule: rest.to_string(),
        }
    } else if let Some(rest) = spec.strip_prefix("at:") {
        ScheduleTrigger::At {
            at: parse_instant(rest)?,
        }
    } else {
        ScheduleTrigger::Cron {
            expression: spec.to_string(),
        }
    };
    schedule_spec_value(trigger, timezone, jitter_secs)
}

/// An RFC 3339 instant with an explicit offset
/// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>) as UTC. A time with
/// no offset is refused rather than read in the machine's zone.
pub fn parse_instant(raw: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .map(|instant| instant.with_timezone(&chrono::Utc))
        .map_err(|error| {
            anyhow::anyhow!(
                "{raw:?} is not an RFC 3339 instant with an explicit offset \
                 (like 2026-12-01T09:00:00+01:00 or ...Z): {error}"
            )
        })
}

/// The wire JSON of a [`ScheduleSpec`] with `trigger`, `timezone` and
/// `jitter_secs`.
fn schedule_spec_value(
    trigger: ScheduleTrigger,
    timezone: &str,
    jitter_secs: u32,
) -> Result<Value> {
    Ok(serde_json::to_value(ScheduleSpec {
        trigger,
        timezone: timezone.to_string(),
        jitter_secs,
        natural_language_hint: None,
    })?)
}

/// Map the operator-facing `--misfire <SPEC>` flag onto the JSON
/// shape `MisfirePolicy` expects.  Accepts `runonce` (the default) and
/// `runall:<WINDOW_SECS>`.
pub fn misfire_policy_from_cli(spec: &str) -> Result<Value> {
    if spec.eq_ignore_ascii_case("runonce") {
        Ok(json!({ "kind": "run_once" }))
    } else if let Some(rest) = spec.strip_prefix("runall:") {
        let secs: u64 = rest
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid catch-up window in --misfire runall:{rest}"))?;
        Ok(json!({ "kind": "run_all", "catch_up_window_secs": secs }))
    } else {
        anyhow::bail!("invalid --misfire value {spec:?}; expected `runonce` or `runall:<SECS>`")
    }
}

/// Build the `CreateScheduledTaskRequest` body for `POST
/// /api/v1/scheduled-tasks` from the operator-supplied `ah task
/// --schedule ...` flags.
///
/// `task_payload` is the regular `/api/v1/tasks` body the operator
/// would have POSTed for a one-off task; the host stores it verbatim
/// inside the scheduled task's `target_spec_json` and re-POSTs it on
/// every fire.
#[allow(clippy::too_many_arguments)]
pub fn build_scheduled_task_create_body(
    name: &str,
    description: Option<&str>,
    schedule: Value,
    task_payload: Value,
    concurrency: ConcurrencyOpt,
    misfire: Value,
    timeout_secs: Option<u32>,
    notify_on_failure: bool,
) -> Value {
    let mut body = json!({
        "name": name,
        "schedule": schedule,
        "target": {
            "kind": "task",
            "task_payload_json": task_payload,
        },
        "concurrency_policy": concurrency.as_wire(),
        "misfire_policy": misfire,
        "notify_on_failure": notify_on_failure,
    });
    if let Some(desc) = description {
        body["description"] = json!(desc);
    }
    if let Some(secs) = timeout_secs {
        body["timeout_secs"] = json!(secs);
    }
    body
}

// ---------------------------------------------------------------------
// Subcommand impls
// ---------------------------------------------------------------------

impl ScheduledTaskCommands {
    /// Execute the chosen subcommand.
    pub async fn run(self, config: &Config) -> Result<()> {
        match self {
            ScheduledTaskCommands::List(args) => args.run(config).await,
            ScheduledTaskCommands::Show(args) => {
                args.run(config, "scheduled-task show", "GET").await
            }
            ScheduledTaskCommands::Pause(args) => {
                args.run(config, "scheduled-task pause", "POST_PAUSE").await
            }
            ScheduledTaskCommands::Resume(args) => {
                args.run(config, "scheduled-task resume", "POST_RESUME").await
            }
            ScheduledTaskCommands::Trigger(args) => args.run(config).await,
            ScheduledTaskCommands::Delete(args) => {
                args.run(config, "scheduled-task delete", "DELETE").await
            }
            ScheduledTaskCommands::Runs(args) => args.run(config).await,
            ScheduledTaskCommands::CancelRun(args) => args.run(config).await,
            ScheduledTaskCommands::ValidateSchedule(args) => args.run(config).await,
        }
    }
}

impl ListArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client(config)?;
        let mut path = String::from("/api/v1/scheduled-tasks?");
        if self.include_disabled {
            path.push_str("include_disabled=true&");
        }
        if let Some(p) = self.paused {
            path.push_str(&format!("paused={p}&"));
        }
        if self.include_retired {
            path.push_str("include_retired=true&");
        }
        let mut value: Value = target.get_json(&path).await?;
        if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
            items.iter_mut().for_each(annotate_managed);
        }
        print_json_value(value)
    }
}

/// Add `managed_by` to a scheduled task's JSON when a practice owns it:
/// "practice <title>" — the owning Extension's title, else its name — so
/// `list` and `show` say which practice manages the task, and that its
/// parameters change through that practice's options
/// (`specs/Enabled-Practices.md` § "Practice-owned server resources").
fn annotate_managed(task: &mut Value) {
    let Some(owner) = task.get("owner").filter(|owner| owner.is_object()) else {
        return;
    };
    let practice = owner
        .get("extension_title")
        .and_then(Value::as_str)
        .or_else(|| owner.get("extension").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    task["managed_by"] = json!(format!("practice {practice}"));
}

/// The server's own explanation of a refused request: a scheduled-task
/// refusal carries it as `detail` (for a practice-owned task, the owning
/// Extension and the option that controls the field), which is relayed
/// instead of the raw response.
fn relay_refusal(error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    let detail = message
        .find('{')
        .and_then(|start| serde_json::from_str::<Value>(&message[start..]).ok())
        .and_then(|body| body.get("detail").and_then(Value::as_str).map(str::to_string));
    match detail {
        Some(detail) => anyhow::anyhow!("refused: {detail}"),
        None => error,
    }
}

impl IdArgs {
    pub async fn run(self, config: &Config, _label: &str, method: &str) -> Result<()> {
        let target = self.rest.client(config)?;
        let path = format!("/api/v1/scheduled-tasks/{}", self.id);
        let mut value: Value = match method {
            "GET" => target.get_json(&path).await.map_err(relay_refusal)?,
            "DELETE" => {
                let _: Value = target.delete_empty_ok(&path).await.map_err(relay_refusal)?;
                json!({ "status": "deleted", "id": self.id })
            }
            "POST_PAUSE" => {
                target.post_empty(&format!("{path}/pause")).await.map_err(relay_refusal)?
            }
            "POST_RESUME" => {
                target.post_empty(&format!("{path}/resume")).await.map_err(relay_refusal)?
            }
            _ => unreachable!("unknown ScheduledTaskCommands IdArgs verb"),
        };
        annotate_managed(&mut value);
        print_json_value(value)
    }
}

impl TriggerArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client(config)?;
        let mut body = json!({});
        if let Some(prompt) = &self.override_prompt {
            body["override_prompt"] = json!(prompt);
        }
        if !self.labels.is_empty() {
            body["labels"] = json!(self.labels);
        }
        let path = format!("/api/v1/scheduled-tasks/{}/trigger", self.id);
        let value: Value = target.post_json(&path, &body).await.map_err(relay_refusal)?;
        print_json_value(value)
    }
}

impl RunsArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client(config)?;
        let mut path = format!("/api/v1/scheduled-tasks/{}/runs?", self.id);
        if let Some(limit) = self.limit {
            path.push_str(&format!("limit={limit}&"));
        }
        if let Some(state) = &self.state {
            path.push_str(&format!("state={state}&"));
        }
        if let Some(since) = &self.since {
            path.push_str(&format!("since={since}&"));
        }
        let value: Value = target.get_json(&path).await?;
        print_json_value(value)
    }
}

impl CancelRunArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client(config)?;
        let path = format!(
            "/api/v1/scheduled-tasks/{}/runs/{}/cancel",
            self.id, self.run_id
        );
        let value: Value = target.post_empty(&path).await?;
        print_json_value(value)
    }
}

impl ValidateScheduleArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client(config)?;
        let trigger = match (
            self.cron.as_deref(),
            self.interval_secs,
            self.rrule.as_deref(),
            self.at.as_deref(),
        ) {
            (Some(expr), None, None, None) => ScheduleTrigger::Cron {
                expression: expr.to_string(),
            },
            (None, Some(secs), None, None) => ScheduleTrigger::Interval {
                every_secs: secs,
                anchor_at: None,
            },
            (None, None, Some(rule), None) => ScheduleTrigger::RRule {
                rule: rule.to_string(),
            },
            (None, None, None, Some(at)) => ScheduleTrigger::At {
                at: parse_instant(at)?,
            },
            _ => anyhow::bail!(
                "validate-schedule requires exactly one of --cron / --interval-secs / --rrule / --at"
            ),
        };
        let body = json!({
            "schedule": schedule_spec_value(trigger, &self.timezone, self.jitter)?,
            "count": self.count,
        });
        let value: Value =
            target.post_json("/api/v1/scheduled-tasks/validate-schedule", &body).await?;
        print_json_value(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn schedule_spec_cron_round_trip() {
        let v = schedule_spec_from_cli("0 * * * *", "UTC", 0).unwrap();
        assert_eq!(v["trigger"]["kind"], "cron");
        assert_eq!(v["trigger"]["expression"], "0 * * * *");
        assert_eq!(v["timezone"], "UTC");
        assert_eq!(v["jitter_secs"], 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn schedule_spec_at_takes_an_instant_with_an_offset_only() {
        let v = schedule_spec_from_cli("at:2026-12-01T09:00:00+01:00", "UTC", 0).unwrap();
        assert_eq!(v["trigger"]["kind"], "at");
        // Stored as the UTC instant the offset names.
        assert_eq!(v["trigger"]["at"], "2026-12-01T08:00:00Z");
        for bad in ["at:2026-12-01T09:00:00", "at:tomorrow", "at:"] {
            assert!(schedule_spec_from_cli(bad, "UTC", 0).is_err(), "{bad}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn schedule_spec_interval_round_trip() {
        let v = schedule_spec_from_cli("every:300", "Europe/Berlin", 30).unwrap();
        assert_eq!(v["trigger"]["kind"], "interval");
        assert_eq!(v["trigger"]["every_secs"], 300);
        assert_eq!(v["timezone"], "Europe/Berlin");
        assert_eq!(v["jitter_secs"], 30);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn schedule_spec_rrule_round_trip() {
        let v = schedule_spec_from_cli("rrule:FREQ=DAILY;BYHOUR=9", "America/New_York", 0).unwrap();
        // The server's tag (`ScheduleTrigger` is snake_case-tagged).
        assert_eq!(v["trigger"]["kind"], "r_rule");
        assert_eq!(v["trigger"]["rule"], "FREQ=DAILY;BYHOUR=9");
        let parsed: ScheduleSpec = serde_json::from_value(v).expect("the server's shape");
        assert!(matches!(parsed.trigger, ScheduleTrigger::RRule { .. }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn misfire_policy_runonce_round_trip() {
        let v = misfire_policy_from_cli("runonce").unwrap();
        assert_eq!(v["kind"], "run_once");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn misfire_policy_runall_with_window() {
        let v = misfire_policy_from_cli("runall:7200").unwrap();
        assert_eq!(v["kind"], "run_all");
        assert_eq!(v["catch_up_window_secs"], 7200);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn misfire_policy_invalid_rejected() {
        assert!(misfire_policy_from_cli("nope").is_err());
        assert!(misfire_policy_from_cli("runall:abc").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn managed_tasks_are_annotated_and_refusals_relayed() {
        let mut owned = json!({
            "id": "t1",
            "owner": { "extension": "fixture-practice", "extension_title": "Fixture practice" },
        });
        annotate_managed(&mut owned);
        assert_eq!(owned["managed_by"], "practice Fixture practice");
        let mut manual = json!({ "id": "t2", "owner": null });
        annotate_managed(&mut manual);
        assert!(manual.get("managed_by").is_none());

        let refused = anyhow::anyhow!(
            "REST request failed with HTTP 409 Conflict: {}",
            json!({ "error": "scheduled_task_managed", "detail": "managed by practice X" })
        );
        assert_eq!(
            relay_refusal(refused).to_string(),
            "refused: managed by practice X"
        );
        let other = anyhow::anyhow!("connection refused");
        assert_eq!(relay_refusal(other).to_string(), "connection refused");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_scheduled_task_create_body_basic() {
        let schedule = schedule_spec_from_cli("0 * * * *", "UTC", 0).unwrap();
        let payload = json!({ "prompt": "hello", "workspace_id": "ws-1" });
        let body = build_scheduled_task_create_body(
            "hourly-marketing",
            Some("Marketing hashtag scan"),
            schedule,
            payload.clone(),
            ConcurrencyOpt::Forbid,
            misfire_policy_from_cli("runonce").unwrap(),
            Some(3600),
            true,
        );
        assert_eq!(body["name"], "hourly-marketing");
        assert_eq!(body["description"], "Marketing hashtag scan");
        assert_eq!(body["target"]["kind"], "task");
        assert_eq!(body["target"]["task_payload_json"]["prompt"], "hello");
        assert_eq!(body["concurrency_policy"], "Forbid");
        assert_eq!(body["misfire_policy"]["kind"], "run_once");
        assert_eq!(body["timeout_secs"], 3600);
        assert_eq!(body["notify_on_failure"], true);
        assert_eq!(body["schedule"]["trigger"]["kind"], "cron");
    }
}
