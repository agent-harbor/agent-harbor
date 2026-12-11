// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud aws doctor`: an account checked against the contract
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ6 and "The doctor").
//!
//! One read-only check per requirement, each `pass`, `fail` or
//! `not-applicable`, with the bound of AWC-AREQ5 and, optionally, the canary
//! (the only check that creates anything). Two identities make the calls:
//!
//! - the **adapter** the host launches through ([`AwsEc2Orchestrator`], its
//!   configured credential source): the credential check mints its session,
//!   and the EC2 reads (the limits' count, the network, the managed images
//!   and snapshots) and the canary run under it, as a launch would;
//! - the **auditor**, the operator's own AWS identity from the default chain
//!   (environment, profile or SSO: the contract's source 3, "for a person at a
//!   terminal ... and for the one-time setup"), which reads what the
//!   provisioner may not: IAM (`GetRole`, the policy simulator's
//!   `SimulatePrincipalPolicy`), the reaper's Lambda function and its
//!   EventBridge schedule, the budget and its action, and the service quota.
//!
//! Role capabilities, tag enforcement and the allowlists are checked through
//! the IAM policy simulator, not by reading policy text (AWC-AREQ3): each
//! request of [`DOCTOR_PROBES_JSON`] is simulated for the provisioner role
//! (`SimulatePrincipalPolicy`, which evaluates the role's policies and its
//! permission boundary;
//! <https://docs.aws.amazon.com/IAM/latest/APIReference/API_SimulatePrincipalPolicy.html>)
//! and its `EvalDecision` compared with the expected one.
//!
//! Every check records which endpoints it reached and whether each was an
//! override ([`Evidence`]): a check that reached any endpoint override (a
//! recording or a stand-in, as every test does) is `recorded`, never `live`,
//! and the report says so, so a green doctor run against recordings is never
//! read as a proof of an account (the manager's condition of 2026-12-05).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use ah_vm::{VmCreateOptions, VmError};

use crate::CloudOrchestrator as _;
use crate::aws::{AwsEc2Orchestrator, AwsLaunchOptions};
use crate::aws_credentials::{AwsCredentialProvider, AwsCredentials, AwsEnvironment};
use crate::aws_doctor_gate::DEFAULT_MAX_AGE;
use crate::aws_query::{CallCredentials, QueryCall, QueryService};
use crate::aws_session::{AwsCredentialSource, AwsSessionContext, ResolvedCredentialSource};
use crate::creds::CredentialSource;
use crate::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};

/// The simulator requests the doctor makes, shared with the independent
/// local check of the reference policies
/// (`crates/ah-cloud-vm/tests/aws_doctor_reference_policies.py`).
pub const DOCTOR_PROBES_JSON: &str = include_str!("aws_doctor_probes.json");

/// The report's format version.
pub const REPORT_VERSION: u32 = 1;

/// EC2's "Running On-Demand Standard (A, C, D, H, I, M, R, T, Z) instances"
/// vCPU quota (<https://docs.aws.amazon.com/ec2/latest/instancetypes/ec2-instance-quotas.html>).
pub const STANDARD_VCPU_QUOTA_CODE: &str = "L-1216C47A";

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

/// A check's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// The account meets the requirement.
    Pass,
    /// It does not.
    Fail,
    /// The requirement does not apply (named why in the summary).
    NotApplicable,
}

impl Verdict {
    /// Whether this verdict fails the doctor (and the launch gate).
    pub fn is_failure(self) -> bool {
        self == Self::Fail
    }

    fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "FAIL",
            Self::NotApplicable => "n/a",
        }
    }
}

/// Where a check's answers came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceMode {
    /// Only local state (configuration, the vault's metadata) was read.
    Local,
    /// Every endpoint reached was the service's own AWS endpoint.
    Live,
    /// At least one endpoint reached was an override (a recording, a
    /// stand-in or a mock), so the answer proves nothing about an account.
    Recorded,
}

/// The endpoints a check reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// [`EvidenceMode`].
    pub mode: EvidenceMode,
    /// `<service> <url>` for each endpoint reached, `(override)` marked.
    pub endpoints: Vec<String>,
}

impl Evidence {
    fn local() -> Self {
        Self {
            mode: EvidenceMode::Local,
            endpoints: Vec::new(),
        }
    }

    fn note(&mut self, service: &str, url: &str, overridden: bool) {
        let entry = if overridden {
            format!("{service} {url} (override)")
        } else {
            format!("{service} {url}")
        };
        if !self.endpoints.contains(&entry) {
            self.endpoints.push(entry);
        }
        self.mode = match (self.mode, overridden) {
            (_, true) | (EvidenceMode::Recorded, _) => EvidenceMode::Recorded,
            _ => EvidenceMode::Live,
        };
    }

    fn merge(&mut self, other: &Evidence) {
        for e in &other.endpoints {
            let overridden = e.ends_with(" (override)");
            let mut parts = e.trim_end_matches(" (override)").splitn(2, ' ');
            let service = parts.next().unwrap_or_default().to_string();
            let url = parts.next().unwrap_or_default().to_string();
            self.note(&service, &url, overridden);
        }
    }
}

/// One check's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    /// The check's stable id (`credential-source`, …), also the name a
    /// launch gate override states.
    pub id: String,
    /// The contract requirement it checks (`AWC-AREQ2`, …).
    pub requirement: String,
    /// The verdict.
    pub verdict: Verdict,
    /// One sentence.
    pub summary: String,
    /// What was found, one line each.
    pub details: Vec<String>,
    /// How to fix a failure.
    pub remedy: Option<String>,
    /// Where the answers came from.
    pub evidence: Evidence,
    /// Which identity made the check's calls: `operator` (the doctor's own,
    /// from the default chain: [`DoctorReport::operator_identity`]),
    /// `provisioner` (the host's adapter and its session:
    /// [`DoctorReport::provisioner_identity`]), `operator+provisioner`, or
    /// `local` when the check made no call.
    pub identity: String,
}

/// The bound of AWC-AREQ5 the doctor computed for the account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorBound {
    /// `reaper.period` plus `reaper.grace`: how long past its deadline an
    /// `ah:managed` resource may exist.
    pub beyond_deadline_minutes: u64,
    /// `limits.max_deadline`.
    pub max_deadline_minutes: u64,
    /// The longest any managed resource may exist: the two above summed.
    pub max_lifetime_minutes: u64,
    /// `limits.instances`.
    pub max_instances: u32,
    /// `limits.vcpus`.
    pub max_vcpus: u32,
    /// `budget.cap` with `budget.currency`, the monthly spend bound; `None`
    /// when no budget is configured.
    pub budget_cap: Option<String>,
}

impl DoctorBound {
    fn sentence(&self) -> String {
        format!(
            "no ah:managed resource outlives its deadline by more than {} minutes (reaper period \
             plus grace), so none exists longer than {} minutes (limits.max_deadline {} minutes); \
             at most {} instances and {} vCPUs at once; spend bounded by {}",
            self.beyond_deadline_minutes,
            self.max_lifetime_minutes,
            self.max_deadline_minutes,
            self.max_instances,
            self.max_vcpus,
            self.budget_cap.as_deref().unwrap_or("no configured budget")
        )
    }
}

/// The doctor's result, as `--json` prints it and the launch gate reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    /// [`REPORT_VERSION`].
    pub version: u32,
    /// When the doctor ran (UTC, RFC 3339, whole seconds).
    pub checked_at: String,
    /// No check failed.
    pub passed: bool,
    /// No check reached an endpoint override: every answer came from the
    /// account itself (or from local state).
    pub live: bool,
    /// The account the auditor identity belongs to, when it was read.
    pub account: Option<String>,
    /// The provisioner role the checks simulated, when known.
    pub provisioner_role: Option<String>,
    /// The operator identity's ARN (`GetCallerIdentity`), which made the IAM,
    /// Lambda, EventBridge, Budgets and Service Quotas reads.
    pub operator_identity: Option<String>,
    /// The adapter's identity: its session's principal when it mints one,
    /// else its credential source's label.
    pub provisioner_identity: Option<String>,
    /// The credential source the host's adapter resolved (its stable label).
    pub credential_source: Option<String>,
    /// The fingerprint of the host's `[cloud.aws]` configuration checked.
    pub config_fingerprint: String,
    /// The bound of AWC-AREQ5.
    pub bound: DoctorBound,
    /// Every check, in the contract's order.
    pub checks: Vec<CheckResult>,
}

impl DoctorReport {
    /// The failed checks.
    pub fn failed(&self) -> Vec<&CheckResult> {
        self.checks.iter().filter(|c| c.verdict.is_failure()).collect()
    }

    /// The check `id`.
    pub fn check(&self, id: &str) -> Option<&CheckResult> {
        self.checks.iter().find(|c| c.id == id)
    }

    /// The report as text, one block per check.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "ah cloud aws doctor ({}): {}\n",
            self.checked_at,
            if self.passed { "PASSED" } else { "FAILED" }
        ));
        if !self.live {
            out.push_str(
                "NOTE: some checks ran against endpoint overrides (recordings or stand-ins), not \
                 the account; this result proves nothing about an account and does not admit a \
                 real launch.\n",
            );
        }
        out.push_str(&format!(
            "account: {}; provisioner role: {}; credential source: {}\n",
            self.account.as_deref().unwrap_or("unknown"),
            self.provisioner_role.as_deref().unwrap_or("none"),
            self.credential_source.as_deref().unwrap_or("none"),
        ));
        for check in &self.checks {
            out.push_str(&format!(
                "[{:>4}] {} ({}): {} [{}]\n",
                check.verdict.label(),
                check.id,
                check.requirement,
                check.summary,
                match check.evidence.mode {
                    EvidenceMode::Local => "local",
                    EvidenceMode::Live => "live",
                    EvidenceMode::Recorded => "RECORDED",
                }
            ));
            let who = match check.identity.as_str() {
                "operator" => format!(
                    "operator {}",
                    self.operator_identity.as_deref().unwrap_or("(default chain)")
                ),
                "provisioner" => format!(
                    "provisioner {}",
                    self.provisioner_identity.as_deref().unwrap_or("(adapter)")
                ),
                "operator+provisioner" => format!(
                    "operator {} and provisioner {}",
                    self.operator_identity.as_deref().unwrap_or("(default chain)"),
                    self.provisioner_identity.as_deref().unwrap_or("(adapter)")
                ),
                other => other.to_string(),
            };
            out.push_str(&format!("         as: {who}\n"));
            for d in &check.details {
                out.push_str(&format!("         {d}\n"));
            }
            if let Some(r) = &check.remedy {
                out.push_str(&format!("         remedy: {r}\n"));
            }
        }
        out.push_str(&format!("bound: {}\n", self.bound.sentence()));
        out
    }
}

// ---------------------------------------------------------------------------
// The parameters
// ---------------------------------------------------------------------------

/// The contract parameters the doctor reads beyond the adapter's own
/// (`[cloud.aws.reaper]`, `[cloud.aws.budget]`, `[cloud.aws.boundary]`,
/// `[cloud.aws.doctor]` of the host's configuration; the reference module's
/// `ah_config` output carries each).
#[derive(Debug, Clone, PartialEq)]
pub struct DoctorParameters {
    /// `reaper.function-name`: the reaper's Lambda function.
    pub reaper_function: Option<String>,
    /// `reaper.period-minutes` (default 10).
    pub reaper_period_minutes: u64,
    /// `reaper.grace-minutes` (default 5).
    pub reaper_grace_minutes: u64,
    /// `budget.name`.
    pub budget_name: Option<String>,
    /// `budget.cap`.
    pub budget_cap: Option<f64>,
    /// `budget.currency` (default `USD`).
    pub budget_currency: String,
    /// `boundary.arn`: the boundary the provisioner role must carry; unset,
    /// any boundary is accepted.
    pub boundary_arn: Option<String>,
    /// `boundary.scp`: a service control policy caps the provisioner instead
    /// of a permission boundary.
    pub boundary_scp: bool,
    /// `doctor.max-age-days` (default 7).
    pub max_age: Duration,
}

impl Default for DoctorParameters {
    fn default() -> Self {
        Self {
            reaper_function: None,
            reaper_period_minutes: 10,
            reaper_grace_minutes: 5,
            budget_name: None,
            budget_cap: None,
            budget_currency: "USD".into(),
            boundary_arn: None,
            boundary_scp: false,
            max_age: DEFAULT_MAX_AGE,
        }
    }
}

/// The keys of each doctor table under `[cloud.aws]`.
const REAPER_KEYS: &[&str] = &["function-name", "period-minutes", "grace-minutes"];
const BUDGET_KEYS: &[&str] = &["name", "cap", "currency"];
const BOUNDARY_KEYS: &[&str] = &["arn", "scp"];
const DOCTOR_KEYS: &[&str] = &["max-age-days"];

impl DoctorParameters {
    /// Read them from the host's `[cloud.aws]` table (as JSON). An unknown
    /// key or a malformed value is an error naming it.
    pub fn from_config_table(table: &serde_json::Value) -> Result<Self, String> {
        let mut params = Self::default();
        let sub = |name: &str,
                   keys: &[&str]|
         -> Result<serde_json::Map<String, serde_json::Value>, String> {
            match table.get(name) {
                None | Some(serde_json::Value::Null) => Ok(serde_json::Map::new()),
                Some(serde_json::Value::Object(map)) => {
                    let mut out = serde_json::Map::new();
                    for (k, v) in map {
                        let norm = k.replace('_', "-");
                        if !keys.contains(&norm.as_str()) {
                            return Err(format!(
                                "cloud.aws.{name}.{k} is not a known key (known: {})",
                                keys.join(", ")
                            ));
                        }
                        out.insert(norm, v.clone());
                    }
                    Ok(out)
                }
                Some(other) => Err(format!("cloud.aws.{name} must be a table, not {other}")),
            }
        };
        let string =
            |map: &serde_json::Map<String, serde_json::Value>, t: &str, k: &str| match map.get(k) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(None),
                Some(serde_json::Value::String(s)) => Ok(Some(s.trim().to_string())),
                Some(other) => Err(format!("cloud.aws.{t}.{k} must be a string, not {other}")),
            };
        let count =
            |map: &serde_json::Map<String, serde_json::Value>, t: &str, k: &str| match map.get(k) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(v) => v
                    .as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .filter(|n| *n > 0)
                    .map(Some)
                    .ok_or_else(|| {
                        format!("cloud.aws.{t}.{k} must be a positive whole number, not {v}")
                    }),
            };
        let reaper = sub("reaper", REAPER_KEYS)?;
        params.reaper_function = string(&reaper, "reaper", "function-name")?;
        if let Some(n) = count(&reaper, "reaper", "period-minutes")? {
            params.reaper_period_minutes = n;
        }
        if let Some(n) = count(&reaper, "reaper", "grace-minutes")? {
            params.reaper_grace_minutes = n;
        }
        let budget = sub("budget", BUDGET_KEYS)?;
        params.budget_name = string(&budget, "budget", "name")?;
        params.budget_cap = match budget.get("cap") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .ok_or_else(|| {
                        format!("cloud.aws.budget.cap must be a positive number, not {v}")
                    })?,
            ),
        };
        if let Some(c) = string(&budget, "budget", "currency")? {
            params.budget_currency = c;
        }
        let boundary = sub("boundary", BOUNDARY_KEYS)?;
        params.boundary_arn = string(&boundary, "boundary", "arn")?;
        params.boundary_scp = match boundary.get("scp") {
            None | Some(serde_json::Value::Null) => false,
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::String(s)) if s == "true" || s == "false" => s == "true",
            Some(other) => {
                return Err(format!(
                    "cloud.aws.boundary.scp must be true or false, not {other}"
                ));
            }
        };
        let doctor = sub("doctor", DOCTOR_KEYS)?;
        if let Some(days) = count(&doctor, "doctor", "max-age-days")? {
            params.max_age = Duration::from_secs(days.saturating_mul(86_400));
        }
        Ok(params)
    }
}

// ---------------------------------------------------------------------------
// The auditor: the operator's identity, for the reads the provisioner may
// not make
// ---------------------------------------------------------------------------

/// The service endpoint overrides the auditor honours: the AWS SDKs'
/// standard variables
/// (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-ss-endpoints.html>).
#[derive(Debug, Clone, Default)]
pub struct AuditorEndpoints {
    /// `AWS_ENDPOINT_URL_IAM`.
    pub iam: Option<String>,
    /// `AWS_ENDPOINT_URL_STS`.
    pub sts: Option<String>,
    /// `AWS_ENDPOINT_URL_LAMBDA`.
    pub lambda: Option<String>,
    /// `AWS_ENDPOINT_URL_EVENTBRIDGE`.
    pub events: Option<String>,
    /// `AWS_ENDPOINT_URL_BUDGETS`.
    pub budgets: Option<String>,
    /// `AWS_ENDPOINT_URL_SERVICE_QUOTAS`.
    pub service_quotas: Option<String>,
}

impl AuditorEndpoints {
    /// The overrides set in the process environment.
    pub fn from_process() -> Self {
        let var = |n: &str| std::env::var(n).ok().filter(|v| !v.trim().is_empty());
        Self {
            iam: var("AWS_ENDPOINT_URL_IAM"),
            sts: var("AWS_ENDPOINT_URL_STS"),
            lambda: var("AWS_ENDPOINT_URL_LAMBDA"),
            events: var("AWS_ENDPOINT_URL_EVENTBRIDGE"),
            budgets: var("AWS_ENDPOINT_URL_BUDGETS"),
            service_quotas: var("AWS_ENDPOINT_URL_SERVICE_QUOTAS"),
        }
    }
}

/// A JSON-protocol (or REST) service the auditor calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonService {
    Lambda,
    Events,
    Budgets,
    ServiceQuotas,
}

impl JsonService {
    fn signing_name(self) -> &'static str {
        match self {
            Self::Lambda => "lambda",
            Self::Events => "events",
            Self::Budgets => "budgets",
            Self::ServiceQuotas => "servicequotas",
        }
    }

    /// The region requests are signed for: Budgets is a global service
    /// served from `us-east-1`
    /// (<https://docs.aws.amazon.com/general/latest/gr/billing.html>).
    fn signing_region(self, region: &str) -> String {
        match self {
            Self::Budgets => "us-east-1".into(),
            _ => region.to_string(),
        }
    }

    fn default_endpoint(self, region: &str) -> String {
        match self {
            Self::Lambda => format!("https://lambda.{region}.amazonaws.com"),
            Self::Events => format!("https://events.{region}.amazonaws.com"),
            Self::Budgets => "https://budgets.amazonaws.com".into(),
            Self::ServiceQuotas => format!("https://servicequotas.{region}.amazonaws.com"),
        }
    }
}

/// The operator's AWS identity, for the doctor's IAM, Lambda, EventBridge,
/// Budgets and Service Quotas reads.
pub struct Auditor {
    creds: Arc<AwsCredentialProvider>,
    endpoints: AuditorEndpoints,
}

/// One answer of the auditor, with the endpoint it came from.
struct Answer<T> {
    value: Result<T, String>,
    url: String,
    overridden: bool,
}

impl Auditor {
    /// An auditor over `creds` with `endpoints`.
    pub fn new(creds: Arc<AwsCredentialProvider>, endpoints: AuditorEndpoints) -> Self {
        Self { creds, endpoints }
    }

    /// The operator's identity from the default chain (environment, shared
    /// profile or SSO, instance role) and the process's endpoint overrides.
    /// Resolves nothing yet.
    pub fn from_process() -> Result<Self, String> {
        let provider = AwsCredentialProvider::lazy(
            AwsEnvironment::from_process(),
            CredentialSource::Auto,
            crate::aws_credentials::DEFAULT_REFRESH_MARGIN,
        )
        .map_err(|e| format!("the doctor's own AWS identity (the default chain): {e}"))?;
        Ok(Self::new(
            Arc::new(provider),
            AuditorEndpoints::from_process(),
        ))
    }

    fn credentials(&self) -> Result<AwsCredentials, String> {
        self.creds
            .current()
            .map_err(|e| format!("the doctor's own AWS identity (the default chain): {e}"))
    }

    fn query(
        &self,
        service: QueryService,
        action: &str,
        params: Vec<(String, String)>,
    ) -> Answer<String> {
        let endpoint = match service {
            QueryService::Iam => self.endpoints.iam.clone(),
            QueryService::Sts => self.endpoints.sts.clone(),
        };
        let creds = match self.credentials() {
            Ok(c) => c,
            Err(e) => {
                return Answer {
                    value: Err(e),
                    url: endpoint.clone().unwrap_or_default(),
                    overridden: endpoint.is_some(),
                };
            }
        };
        let call = QueryCall::signed(
            service,
            endpoint.as_deref(),
            &creds.region,
            action,
            params,
            CallCredentials {
                access_key_id: &creds.access_key_id,
                secret_access_key: &creds.secret_access_key,
                session_token: creds.session_token.as_deref(),
            },
        );
        let url = call.endpoint.clone();
        Answer {
            value: crate::aws_query::execute(call).map_err(|e| e.to_string()),
            url,
            overridden: endpoint.is_some(),
        }
    }

    /// A signed request to a JSON-protocol service (`target` set: a
    /// `POST /` with `X-Amz-Target`) or a REST `GET` of `path` (Lambda).
    fn json(
        &self,
        service: JsonService,
        region: &str,
        target: Option<&str>,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Answer<serde_json::Value> {
        let endpoint = match service {
            JsonService::Lambda => self.endpoints.lambda.clone(),
            JsonService::Events => self.endpoints.events.clone(),
            JsonService::Budgets => self.endpoints.budgets.clone(),
            JsonService::ServiceQuotas => self.endpoints.service_quotas.clone(),
        };
        let overridden = endpoint.is_some();
        let base = endpoint.unwrap_or_else(|| service.default_endpoint(region));
        let url = format!("{}{path}", base.trim_end_matches('/'));
        let value = self.credentials().and_then(|creds| {
            signed_json_request(
                &creds,
                service.signing_name(),
                &service.signing_region(region),
                &url,
                target,
                body.map(|b| b.to_string().into_bytes()),
            )
        });
        Answer {
            value,
            url: base,
            overridden,
        }
    }
}

/// How long one of the auditor's JSON or REST calls may take.
const JSON_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Send one SigV4-signed request and parse its JSON answer. A `target`
/// makes it a JSON 1.1 `POST` (`X-Amz-Target`,
/// `application/x-amz-json-1.1`); without one it is a `GET` (Lambda's REST
/// API). Runs on its own thread with a blocking client, like
/// [`crate::aws_query::execute`].
fn signed_json_request(
    creds: &AwsCredentials,
    service: &str,
    region: &str,
    url: &str,
    target: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<serde_json::Value, String> {
    const JSON_CONTENT_TYPE: &str = "application/x-amz-json-1.1";
    let parsed = url::Url::parse(url).map_err(|e| format!("endpoint `{url}`: {e}"))?;
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        (None, _) => return Err(format!("endpoint `{url}` has no host")),
    };
    let method = if target.is_some() { "POST" } else { "GET" };
    let body = body.unwrap_or_default();
    let mut headers = vec![("Host".to_string(), host)];
    if let Some(t) = target {
        headers.push(("Content-Type".to_string(), JSON_CONTENT_TYPE.to_string()));
        headers.push(("X-Amz-Target".to_string(), t.to_string()));
    }
    let signed = crate::sigv4::sign(
        &SignableRequest {
            method: method.to_string(),
            path: parsed.path().to_string(),
            headers: headers.clone(),
            body: body.clone(),
        },
        &SigningParams {
            credentials: SigningCredentials {
                access_key_id: &creds.access_key_id,
                secret_access_key: &creds.secret_access_key,
                session_token: creds.session_token.as_deref(),
            },
            region,
            service,
            time: Utc::now(),
            normalize_path: true,
            sign_body: true,
            token_placement: SessionTokenPlacement::Signed,
            location: SignatureLocation::Headers,
        },
    );
    let url = url.to_string();
    let extra: Vec<(String, String)> = headers
        .into_iter()
        .filter(|(n, _)| n != "Host")
        .chain(signed.headers_to_add)
        .collect();
    let (status, text) = std::thread::scope(|scope| {
        scope
            .spawn(move || -> Result<(u16, String), String> {
                let client = reqwest::blocking::Client::builder()
                    .timeout(JSON_CALL_TIMEOUT)
                    .build()
                    .map_err(|e| e.to_string())?;
                let mut req = if method == "POST" {
                    client.post(&url).body(body)
                } else {
                    client.get(&url)
                };
                for (name, value) in extra {
                    req = req.header(name, value);
                }
                let resp = req.send().map_err(|e| e.to_string())?;
                let status = resp.status().as_u16();
                Ok((status, resp.text().map_err(|e| e.to_string())?))
            })
            .join()
            .map_err(|_| "the request thread panicked".to_string())
            .and_then(|r| r)
    })?;
    let value: serde_json::Value = if text.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).map_err(|e| format!("HTTP {status}, not JSON: {e}"))?
    };
    if !(200..300).contains(&status) {
        let code = value
            .get("__type")
            .or_else(|| value.get("Type"))
            .and_then(|v| v.as_str())
            .map(|s| s.rsplit('#').next().unwrap_or(s).to_string())
            .unwrap_or_else(|| "Unknown".into());
        let message = value
            .get("message")
            .or_else(|| value.get("Message"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        return Err(format!("HTTP {status}: {code}: {message}"));
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// The policy simulator
// ---------------------------------------------------------------------------

/// One context entry of a simulated request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextValue {
    /// `ContextKeyType=string`.
    String(String),
    /// `ContextKeyType=stringList`.
    List(Vec<String>),
}

/// One simulated request and the decision the contract requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// The probe's id (with the region or type it was expanded for).
    pub id: String,
    /// The check it belongs to.
    pub check: String,
    /// `ActionNames.member.1`.
    pub action: String,
    /// `ResourceArns.member.1`.
    pub resource: String,
    /// `ContextEntries`.
    pub context: Vec<(String, ContextValue)>,
    /// The decision must be `allowed` (else `explicitDeny` or
    /// `implicitDeny`).
    pub expect_allowed: bool,
    /// Why.
    pub why: String,
}

#[derive(Deserialize)]
struct ProbeFile {
    other_regions: Vec<String>,
    unbounded_instance_types: Vec<String>,
    probes: Vec<ProbeSpec>,
}

#[derive(Deserialize)]
struct ProbeSpec {
    id: String,
    check: String,
    #[serde(default)]
    expand: Option<String>,
    action: String,
    resource: String,
    context: BTreeMap<String, serde_json::Value>,
    expect: String,
    why: String,
}

/// The values the probes' placeholders take.
#[derive(Debug, Clone)]
pub struct ProbeValues {
    /// `{account}`.
    pub account: String,
    /// `{region}`: the first allowed region.
    pub region: String,
    /// `{prefix}`.
    pub prefix: String,
    /// `{role_arn}`.
    pub role_arn: String,
    /// `{allowed_type}`: the first allowed instance type.
    pub allowed_type: String,
    /// `{deadline}`.
    pub deadline: String,
}

/// The probes of [`DOCTOR_PROBES_JSON`] for `values`, with each `expand`ed
/// probe repeated for every candidate region or instance type the host's
/// allowlists do not hold.
pub fn doctor_probes(
    values: &ProbeValues,
    allowed_regions: &[String],
    allowed_types: &[String],
) -> Result<Vec<Probe>, String> {
    let file: ProbeFile = serde_json::from_str(DOCTOR_PROBES_JSON)
        .map_err(|e| format!("the doctor's probe list does not parse: {e}"))?;
    let mut out = Vec::new();
    for spec in &file.probes {
        let expansions: Vec<(Option<&str>, Option<&str>)> = match spec.expand.as_deref() {
            None => vec![(None, None)],
            Some("other_region") => file
                .other_regions
                .iter()
                .filter(|r| !allowed_regions.contains(r))
                .map(|r| (Some(r.as_str()), None))
                .collect(),
            Some("unbounded_type") => file
                .unbounded_instance_types
                .iter()
                .filter(|t| !allowed_types.contains(t))
                .map(|t| (None, Some(t.as_str())))
                .collect(),
            Some(other) => return Err(format!("probe {}: unknown expand `{other}`", spec.id)),
        };
        for (region, itype) in expansions {
            let fill = |s: &str| {
                let mut s = s
                    .replace("{account}", &values.account)
                    .replace("{region}", &values.region)
                    .replace("{prefix}", &values.prefix)
                    .replace("{role_arn}", &values.role_arn)
                    .replace("{allowed_type}", &values.allowed_type)
                    .replace("{deadline}", &values.deadline);
                if let Some(r) = region {
                    s = s.replace("{other_region}", r);
                }
                if let Some(t) = itype {
                    s = s.replace("{unbounded_type}", t);
                }
                s
            };
            let mut context = Vec::new();
            for (key, value) in &spec.context {
                let value = match value {
                    serde_json::Value::String(v) if v.is_empty() => continue,
                    serde_json::Value::String(v) => ContextValue::String(fill(v)),
                    serde_json::Value::Array(items) => ContextValue::List(
                        items.iter().filter_map(|i| i.as_str()).map(fill).collect(),
                    ),
                    other => {
                        return Err(format!("probe {}: context {key} is {other}", spec.id));
                    }
                };
                context.push((fill(key), value));
            }
            let id = match (region, itype) {
                (Some(r), _) => format!("{}:{r}", spec.id),
                (_, Some(t)) => format!("{}:{t}", spec.id),
                _ => spec.id.clone(),
            };
            out.push(Probe {
                id,
                check: spec.check.clone(),
                action: fill(&spec.action),
                resource: fill(&spec.resource),
                context,
                expect_allowed: match spec.expect.as_str() {
                    "allowed" => true,
                    "denied" => false,
                    other => return Err(format!("probe {}: unknown expect `{other}`", spec.id)),
                },
                why: spec.why.clone(),
            });
        }
    }
    Ok(out)
}

/// One `EvaluationResults` member of a simulator response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulationResult {
    /// `EvalActionName`.
    pub action: String,
    /// `EvalResourceName`.
    pub resource: String,
    /// `EvalDecision`: `allowed`, `explicitDeny` or `implicitDeny`.
    pub decision: String,
}

/// Parse a `SimulatePrincipalPolicy` (or `SimulateCustomPolicy`) response:
/// its evaluation results and, when `IsTruncated`, the `Marker`. Only the
/// direct children of each `EvaluationResults/member` are read, so a
/// `ResourceSpecificResults` member nested in it is not taken for a result
/// (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_EvaluationResult.html>).
pub fn parse_simulation_response(
    xml: &str,
) -> Result<(Vec<SimulationResult>, Option<String>), String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not XML: {e}"))?;
    let result = doc
        .descendants()
        .find(|n| {
            n.has_tag_name("SimulatePrincipalPolicyResult")
                || n.has_tag_name("SimulateCustomPolicyResult")
        })
        .ok_or_else(|| "the response has no Simulate*PolicyResult".to_string())?;
    let child_text = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.children()
            .find(|c| c.has_tag_name(name))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_string())
    };
    let mut out = Vec::new();
    if let Some(results) = result.children().find(|c| c.has_tag_name("EvaluationResults")) {
        for member in results.children().filter(|c| c.has_tag_name("member")) {
            let decision = child_text(member, "EvalDecision")
                .ok_or_else(|| "an evaluation result has no EvalDecision".to_string())?;
            if !["allowed", "explicitDeny", "implicitDeny"].contains(&decision.as_str()) {
                return Err(format!("unknown EvalDecision `{decision}`"));
            }
            out.push(SimulationResult {
                action: child_text(member, "EvalActionName").unwrap_or_default(),
                resource: child_text(member, "EvalResourceName").unwrap_or_default(),
                decision,
            });
        }
    }
    let truncated = child_text(result, "IsTruncated").is_some_and(|t| t == "true");
    let marker = if truncated {
        child_text(result, "Marker")
    } else {
        None
    };
    Ok((out, marker))
}

/// The `SimulatePrincipalPolicy` form of `probe` for `role_arn`.
pub fn simulation_params(role_arn: &str, probe: &Probe) -> Vec<(String, String)> {
    let mut params = vec![
        ("PolicySourceArn".to_string(), role_arn.to_string()),
        ("ActionNames.member.1".to_string(), probe.action.clone()),
        ("ResourceArns.member.1".to_string(), probe.resource.clone()),
    ];
    for (i, (key, value)) in probe.context.iter().enumerate() {
        let n = i + 1;
        params.push((
            format!("ContextEntries.member.{n}.ContextKeyName"),
            key.clone(),
        ));
        let (kind, values) = match value {
            ContextValue::String(v) => ("string", vec![v.clone()]),
            ContextValue::List(vs) => ("stringList", vs.clone()),
        };
        params.push((
            format!("ContextEntries.member.{n}.ContextKeyType"),
            kind.to_string(),
        ));
        for (j, v) in values.into_iter().enumerate() {
            params.push((
                format!(
                    "ContextEntries.member.{n}.ContextKeyValues.member.{}",
                    j + 1
                ),
                v,
            ));
        }
    }
    params
}

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

fn result(
    id: &str,
    requirement: &str,
    verdict: Verdict,
    summary: impl Into<String>,
    details: Vec<String>,
    remedy: Option<&str>,
    evidence: Evidence,
) -> CheckResult {
    CheckResult {
        id: id.to_string(),
        requirement: requirement.to_string(),
        verdict,
        summary: summary.into(),
        details,
        remedy: remedy.map(str::to_string),
        evidence,
        identity: String::new(),
    }
}

/// Which identity a check's calls are made as (see [`CheckResult::identity`]).
fn identity_of(check: &CheckResult) -> &'static str {
    if check.evidence.mode == EvidenceMode::Local {
        return "local";
    }
    match check.id.as_str() {
        "credential-source" | "network" | "managed-images" | "canary" => "provisioner",
        "limits" => "operator+provisioner",
        _ => "operator",
    }
}

/// The provisioner role, as `GetRole` reports it.
#[derive(Debug, Clone)]
struct RoleInfo {
    arn: String,
    name: String,
    boundary_arn: Option<String>,
}

/// The role name of an IAM role ARN (`arn:aws:iam::<acct>:role/<path>/<name>`)
/// or of an assumed-role session ARN
/// (`arn:aws:sts::<acct>:assumed-role/<name>/<session>`).
fn role_name_of(arn: &str) -> Option<String> {
    let resource = arn.splitn(6, ':').nth(5)?;
    if let Some(rest) = resource.strip_prefix("assumed-role/") {
        return rest.split('/').next().filter(|s| !s.is_empty()).map(str::to_string);
    }
    resource
        .strip_prefix("role/")
        .and_then(|rest| rest.rsplit('/').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// What the doctor is given.
pub struct DoctorRun<'a> {
    /// The adapter the host launches through (built from its `[cloud.aws]`).
    pub adapter: &'a AwsEc2Orchestrator,
    /// The operator's identity.
    pub auditor: &'a Auditor,
    /// The doctor's parameters.
    pub params: &'a DoctorParameters,
    /// The fingerprint of the host's `[cloud.aws]` configuration.
    pub config_fingerprint: &'a str,
    /// Run the canary too.
    pub canary: Option<CanaryOptions>,
}

/// The canary's settings.
#[derive(Debug, Clone)]
pub struct CanaryOptions {
    /// The canary's deadline, counted from its launch (15 minutes): the
    /// guest's dead-man and the reaper remove it then if the doctor's own
    /// teardown did not.
    pub deadline_after: Duration,
    /// How the doctor's teardown of the canary is verified.
    pub teardown: crate::aws_teardown::TeardownPolicy,
}

impl Default for CanaryOptions {
    fn default() -> Self {
        Self {
            deadline_after: Duration::from_secs(15 * 60),
            teardown: crate::aws_teardown::TeardownPolicy::default(),
        }
    }
}

/// Run the doctor: every check, the bound, and the canary when asked.
pub fn run_doctor(run: &DoctorRun<'_>) -> DoctorReport {
    let adapter = run.adapter;
    let config = adapter.config();
    let limits = &config.limits;
    let params = run.params;
    let prefix = config.credential.tag_prefix.clone();
    let mut checks = Vec::new();

    // 1. The credential source (AWC-AREQ2).
    let (credential, principal) = check_credential_source(adapter, run.auditor);
    let credential_ok = credential.verdict == Verdict::Pass;
    checks.push(credential);

    // The account the auditor belongs to, and the provisioner role.
    let mut identity_evidence = Evidence::local();
    let caller = run.auditor.query(QueryService::Sts, "GetCallerIdentity", Vec::new());
    identity_evidence.note("sts", &caller.url, caller.overridden);
    let caller_field = |name: &str| {
        caller.value.as_ref().ok().and_then(|xml| {
            roxmltree::Document::parse(xml)
                .ok()
                .and_then(|doc| crate::aws_query::xml_text(&doc, name))
        })
    };
    let account = caller_field("Account");
    let operator_identity = caller_field("Arn");
    let role_name = config
        .credential
        .role_arn
        .as_deref()
        .and_then(role_name_of)
        .or_else(|| principal.as_deref().and_then(role_name_of));
    let role: Option<Result<RoleInfo, String>> = role_name.map(|name| {
        let answer = run.auditor.query(
            QueryService::Iam,
            "GetRole",
            vec![("RoleName".to_string(), name.clone())],
        );
        identity_evidence.note("iam", &answer.url, answer.overridden);
        answer.value.and_then(|xml| parse_get_role(&xml, &name))
    });

    // 2-4 and 8: the simulator's checks, and the boundary.
    let no_role = |id: &str, requirement: &str| {
        result(
            id,
            requirement,
            Verdict::NotApplicable,
            "no provisioner role to check: the credential source assumes none (see \
             credential-source)",
            Vec::new(),
            None,
            Evidence::local(),
        )
    };
    let sim_checks = [
        ("role-capabilities", "AWC-AREQ3"),
        ("tag-enforcement", "AWC-AREQ4"),
        ("allowlists", "AWC-AREQ5 L5"),
    ];
    match &role {
        None => {
            checks.push(no_role("role-capabilities", "AWC-AREQ3"));
            checks.push(no_role("permission-boundary", "AWC-AREQ3"));
            checks.push(no_role("tag-enforcement", "AWC-AREQ4"));
        }
        Some(Err(e)) => {
            for (id, req) in [
                ("role-capabilities", "AWC-AREQ3"),
                ("permission-boundary", "AWC-AREQ3"),
                ("tag-enforcement", "AWC-AREQ4"),
            ] {
                checks.push(result(
                    id,
                    req,
                    Verdict::Fail,
                    format!("the provisioner role could not be read: {e}"),
                    Vec::new(),
                    Some("give the doctor's identity iam:GetRole and iam:SimulatePrincipalPolicy"),
                    identity_evidence.clone(),
                ));
            }
        }
        Some(Ok(role)) => {
            let values = ProbeValues {
                account: account
                    .clone()
                    .unwrap_or_else(|| role.arn.split(':').nth(4).unwrap_or_default().to_string()),
                region: limits.regions.first().cloned().unwrap_or_default(),
                prefix: prefix.clone(),
                role_arn: role.arn.clone(),
                allowed_type: limits.instance_types.first().cloned().unwrap_or_default(),
                deadline: "2030-01-01T00:00:00Z".into(),
            };
            let simulated = simulate_probes(run.auditor, role, &values, limits);
            for (id, req) in sim_checks {
                if id == "allowlists" {
                    continue;
                }
                checks.push(simulator_check(id, req, &simulated, &identity_evidence));
                if id == "role-capabilities" {
                    checks.push(check_boundary(role, params, &identity_evidence));
                }
            }
            // 5. The reaper (AWC-AREQ5 L3).
            checks.push(check_reaper(run.auditor, params, limits));
            // 6. The budget (AWC-AREQ5 L4).
            checks.push(check_budget(
                run.auditor,
                params,
                account.as_deref(),
                Some(&role.name),
                &caller,
            ));
            // 7. The limits (AWC-AREQ5 L5).
            checks.push(check_limits(adapter, run.auditor, limits));
            // 8. The allowlists (AWC-AREQ5 L5).
            checks.push(simulator_check(
                "allowlists",
                "AWC-AREQ5 L5",
                &simulated,
                &identity_evidence,
            ));
        }
    }
    if !matches!(role, Some(Ok(_))) {
        checks.push(check_reaper(run.auditor, params, limits));
        checks.push(check_budget(
            run.auditor,
            params,
            account.as_deref(),
            None,
            &caller,
        ));
        checks.push(check_limits(adapter, run.auditor, limits));
        checks.push(match &role {
            None => no_role("allowlists", "AWC-AREQ5 L5"),
            _ => result(
                "allowlists",
                "AWC-AREQ5 L5",
                Verdict::Fail,
                "the provisioner role could not be read, so the allowlists were not simulated",
                Vec::new(),
                None,
                identity_evidence.clone(),
            ),
        });
    }
    // 9. The network.
    checks.push(check_network(adapter));
    // 10. The managed images and snapshots.
    checks.push(check_managed_images(adapter, params));

    // 11. The canary.
    if let Some(options) = &run.canary {
        let earlier_failed: Vec<String> =
            checks.iter().filter(|c| c.verdict.is_failure()).map(|c| c.id.clone()).collect();
        checks.push(if !earlier_failed.is_empty() || !credential_ok {
            result(
                "canary",
                "AWC-AREQ6",
                Verdict::Fail,
                format!(
                    "not run: the canary spends money only on an account that passed every other \
                     check, and these failed: {}",
                    earlier_failed.join(", ")
                ),
                Vec::new(),
                None,
                Evidence::local(),
            )
        } else {
            run_canary(adapter, params, options)
        });
    }

    let bound = DoctorBound {
        beyond_deadline_minutes: params.reaper_period_minutes + params.reaper_grace_minutes,
        max_deadline_minutes: limits.max_deadline.as_secs() / 60,
        max_lifetime_minutes: limits.max_deadline.as_secs() / 60
            + params.reaper_period_minutes
            + params.reaper_grace_minutes,
        max_instances: limits.instances,
        max_vcpus: limits.vcpus,
        budget_cap: params.budget_cap.map(|c| format!("{c} {} a month", params.budget_currency)),
    };
    for check in &mut checks {
        check.identity = identity_of(check).to_string();
    }
    let passed = !checks.iter().any(|c| c.verdict.is_failure());
    let live = !checks.iter().any(|c| c.evidence.mode == EvidenceMode::Recorded)
        && identity_evidence.mode != EvidenceMode::Recorded;
    DoctorReport {
        version: REPORT_VERSION,
        checked_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        passed,
        live,
        account,
        provisioner_role: match &role {
            Some(Ok(r)) => Some(r.arn.clone()),
            _ => None,
        },
        credential_source: adapter.credential_source().map(|s| s.label().to_string()),
        operator_identity,
        provisioner_identity: principal
            .clone()
            .or_else(|| adapter.credential_source().map(|s| s.label().to_string())),
        config_fingerprint: run.config_fingerprint.to_string(),
        bound,
        checks,
    }
}

fn parse_get_role(xml: &str, name: &str) -> Result<RoleInfo, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("GetRole: not XML: {e}"))?;
    let role = doc
        .descendants()
        .find(|n| n.has_tag_name("Role"))
        .ok_or_else(|| "GetRole: the response has no Role".to_string())?;
    let child_text = |node: roxmltree::Node<'_, '_>, tag: &str| {
        node.children()
            .find(|c| c.has_tag_name(tag))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_string())
    };
    let arn = child_text(role, "Arn").ok_or_else(|| "GetRole: the role has no Arn".to_string())?;
    let boundary_arn = role
        .children()
        .find(|c| c.has_tag_name("PermissionsBoundary"))
        .and_then(|b| child_text(b, "PermissionsBoundaryArn"));
    Ok(RoleInfo {
        arn,
        name: name.to_string(),
        boundary_arn,
    })
}

/// AWC-AREQ2: the adapter's credential source mints a contract session.
fn check_credential_source(
    adapter: &AwsEc2Orchestrator,
    auditor: &Auditor,
) -> (CheckResult, Option<String>) {
    const ID: &str = "credential-source";
    const REQ: &str = "AWC-AREQ2";
    const REMEDY: &str = "add the aws-provisioner vault credential (`ah credentials aws add`, or \
         the reference module's scripts/mint-credential.sh, which runs `ah credentials push --kind \
         aws-provisioner`) or a [cloud.aws.credential] table naming a contract source";
    let fail = |summary: String| {
        (
            result(
                ID,
                REQ,
                Verdict::Fail,
                summary,
                Vec::new(),
                Some(REMEDY),
                Evidence::local(),
            ),
            None,
        )
    };
    match adapter.credential_source() {
        None => fail("the adapter uses fixed credentials and mints no session".into()),
        Some(ResolvedCredentialSource::LegacyAmbient) => fail(format!(
            "the credential source resolves to `{}`: no [cloud.aws.credential] table and no \
             aws-provisioner credential in the vault, so the legacy chain runs, which mints no \
             session and is not narrowed to the run (AWC-AREQ2)",
            ResolvedCredentialSource::LegacyAmbient.label()
        )),
        Some(legacy @ ResolvedCredentialSource::Legacy(_)) => fail(format!(
            "the credential source `{}` selects the legacy chain, which mints no session",
            legacy.label()
        )),
        Some(ResolvedCredentialSource::Session(source)) => {
            let assumes = adapter.config().credential.role_arn.is_some()
                || !matches!(
                    source,
                    AwsCredentialSource::Profile | AwsCredentialSource::Ambient
                );
            if !assumes {
                return fail(format!(
                    "the credential source `{}` has no credential.role-arn, so it makes no \
                     AssumeRole: its session is not narrowed to the run",
                    source.as_str()
                ));
            }
            let mut evidence = Evidence::local();
            let (url, overridden) = match &auditor.endpoints.sts {
                Some(u) => (u.clone(), true),
                None => ("https://sts.<region>.amazonaws.com".to_string(), false),
            };
            evidence.note("sts", &url, overridden);
            match adapter.session_principal() {
                Ok(principal) => {
                    let mut details = vec![format!(
                        "the session's principal: {}",
                        principal.as_deref().unwrap_or("-")
                    )];
                    if source == AwsCredentialSource::Profile {
                        details.push(
                            "the profile source is for a person at a terminal, never the \
                             unattended path (AWC-AREQ2)"
                                .into(),
                        );
                    }
                    (
                        result(
                            ID,
                            REQ,
                            Verdict::Pass,
                            format!("`{}` minted a session narrowed to the run", source.as_str()),
                            details,
                            None,
                            evidence,
                        ),
                        principal,
                    )
                }
                Err(e) => (
                    result(
                        ID,
                        REQ,
                        Verdict::Fail,
                        format!("`{}` could not mint a session: {e}", source.as_str()),
                        Vec::new(),
                        Some(REMEDY),
                        evidence,
                    ),
                    None,
                ),
            }
        }
    }
}

/// One probe with its simulated decision (or the error that prevented it).
type ProbeOutcome = (Probe, Result<String, String>);

/// Every probe's simulated decision, by check.
struct Simulated {
    by_check: BTreeMap<String, Vec<ProbeOutcome>>,
    evidence: Evidence,
}

fn simulate_probes(
    auditor: &Auditor,
    role: &RoleInfo,
    values: &ProbeValues,
    limits: &crate::aws_tags::AwsLimits,
) -> Simulated {
    let mut by_check: BTreeMap<String, Vec<ProbeOutcome>> = BTreeMap::new();
    let mut evidence = Evidence::local();
    let probes = match doctor_probes(values, &limits.regions, &limits.instance_types) {
        Ok(p) => p,
        Err(e) => {
            by_check.entry("role-capabilities".into()).or_default().push((
                Probe {
                    id: "probe-list".into(),
                    check: "role-capabilities".into(),
                    action: String::new(),
                    resource: String::new(),
                    context: Vec::new(),
                    expect_allowed: false,
                    why: String::new(),
                },
                Err(e),
            ));
            return Simulated { by_check, evidence };
        }
    };
    for probe in probes {
        let answer = auditor.query(
            QueryService::Iam,
            "SimulatePrincipalPolicy",
            simulation_params(&role.arn, &probe),
        );
        evidence.note("iam", &answer.url, answer.overridden);
        let decision = answer.value.and_then(|xml| {
            let (results, _) = parse_simulation_response(&xml)?;
            results
                .into_iter()
                .find(|r| r.action == probe.action)
                .map(|r| r.decision)
                .ok_or_else(|| format!("the simulator answered nothing for {}", probe.action))
        });
        by_check.entry(probe.check.clone()).or_default().push((probe, decision));
    }
    Simulated { by_check, evidence }
}

fn simulator_check(
    id: &str,
    requirement: &str,
    simulated: &Simulated,
    identity: &Evidence,
) -> CheckResult {
    let mut evidence = identity.clone();
    evidence.merge(&simulated.evidence);
    let Some(probes) = simulated.by_check.get(id).filter(|p| !p.is_empty()) else {
        return result(
            id,
            requirement,
            Verdict::Fail,
            "no simulator request was made for this check",
            Vec::new(),
            None,
            evidence,
        );
    };
    let mut wrong = Vec::new();
    let mut details = Vec::new();
    for (probe, decision) in probes {
        match decision {
            Ok(d) => {
                let allowed = d == "allowed";
                let line = format!("{}: {} on {} → {d}", probe.id, probe.action, probe.resource);
                if allowed != probe.expect_allowed {
                    wrong.push(format!(
                        "{line}, but the contract requires it {} ({})",
                        if probe.expect_allowed {
                            "allowed"
                        } else {
                            "denied"
                        },
                        probe.why
                    ));
                } else {
                    details.push(line);
                }
            }
            Err(e) => wrong.push(format!("{}: the simulator call failed: {e}", probe.id)),
        }
    }
    if wrong.is_empty() {
        result(
            id,
            requirement,
            Verdict::Pass,
            format!(
                "the IAM policy simulator agrees on all {} requests",
                probes.len()
            ),
            details,
            None,
            evidence,
        )
    } else {
        let remedy = match id {
            "role-capabilities" => {
                "the provisioner must do AWC-AREQ3's Does column and nothing in IAM or \
                 Organizations: compare its policies and boundary with the reference module's \
                 policies.tf"
            }
            "tag-enforcement" => {
                "require the contract's tags on create (aws:RequestTag) and ah:managed on \
                 changes (aws:ResourceTag), as the reference policies do"
            }
            _ => {
                "deny other regions and instance types in the boundary (aws:RequestedRegion, \
                 ec2:InstanceType), matching [cloud.aws.limits] regions and instance-types"
            }
        };
        let mut all = wrong.clone();
        all.extend(details);
        result(
            id,
            requirement,
            Verdict::Fail,
            format!(
                "{} of {} simulated requests contradict the contract",
                wrong.len(),
                probes.len()
            ),
            all,
            Some(remedy),
            evidence,
        )
    }
}

fn check_boundary(role: &RoleInfo, params: &DoctorParameters, identity: &Evidence) -> CheckResult {
    const ID: &str = "permission-boundary";
    const REQ: &str = "AWC-AREQ3";
    if params.boundary_scp {
        return result(
            ID,
            REQ,
            Verdict::NotApplicable,
            "boundary.scp: a service control policy caps the provisioner instead of a permission \
             boundary; the simulator's requests above evaluate it",
            Vec::new(),
            None,
            identity.clone(),
        );
    }
    match (&role.boundary_arn, &params.boundary_arn) {
        (None, _) => result(
            ID,
            REQ,
            Verdict::Fail,
            format!(
                "the provisioner role {} has no permission boundary",
                role.arn
            ),
            Vec::new(),
            Some(
                "attach the boundary (the reference module's provisioner_boundary_arn) or set [cloud.aws.boundary] scp = true",
            ),
            identity.clone(),
        ),
        (Some(have), Some(want)) if have != want => result(
            ID,
            REQ,
            Verdict::Fail,
            format!("the provisioner's boundary is {have}, not boundary.arn {want}"),
            Vec::new(),
            Some(
                "attach the configured boundary, or set [cloud.aws.boundary] arn to the one attached",
            ),
            identity.clone(),
        ),
        (Some(have), _) => result(
            ID,
            REQ,
            Verdict::Pass,
            format!("the provisioner role carries the boundary {have}"),
            Vec::new(),
            None,
            identity.clone(),
        ),
    }
}

/// The minutes of an EventBridge `rate(...)` expression
/// (<https://docs.aws.amazon.com/eventbridge/latest/userguide/eb-scheduled-rule-pattern.html>).
fn rate_minutes(expression: &str) -> Option<u64> {
    let inner = expression.trim().strip_prefix("rate(")?.strip_suffix(')')?;
    let mut parts = inner.split_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let unit = parts.next()?;
    match unit {
        "minute" | "minutes" => Some(n),
        "hour" | "hours" => Some(n * 60),
        "day" | "days" => Some(n * 1440),
        _ => None,
    }
}

fn check_reaper(
    auditor: &Auditor,
    params: &DoctorParameters,
    limits: &crate::aws_tags::AwsLimits,
) -> CheckResult {
    const ID: &str = "reaper";
    const REQ: &str = "AWC-AREQ5 L3";
    let mut evidence = Evidence::local();
    let Some(function) = &params.reaper_function else {
        return result(
            ID,
            REQ,
            Verdict::Fail,
            "no reaper is configured ([cloud.aws.reaper] function-name)",
            Vec::new(),
            Some(
                "deploy the reaper (the reference module's reaper) and set [cloud.aws.reaper] function-name",
            ),
            evidence,
        );
    };
    let region = limits.regions.first().cloned().unwrap_or_else(|| "us-east-1".into());
    let fail = |summary: String, evidence: Evidence| {
        result(
            ID,
            REQ,
            Verdict::Fail,
            summary,
            Vec::new(),
            Some("deploy the reaper with a schedule no longer than reaper.period and enable it"),
            evidence,
        )
    };
    let got = auditor.json(
        JsonService::Lambda,
        &region,
        None,
        &format!(
            "/2015-03-31/functions/{}",
            crate::sigv4::uri_encode(function, true)
        ),
        None,
    );
    evidence.note("lambda", &got.url, got.overridden);
    let function_cfg = match got.value {
        Ok(v) => v.get("Configuration").cloned().unwrap_or(serde_json::Value::Null),
        Err(e) => {
            return fail(
                format!("the reaper function {function} was not found: {e}"),
                evidence,
            );
        }
    };
    let state = function_cfg.get("State").and_then(|s| s.as_str()).unwrap_or("Active");
    if state != "Active" {
        return fail(
            format!("the reaper function {function} is {state}, not Active"),
            evidence,
        );
    }
    let Some(function_arn) = function_cfg.get("FunctionArn").and_then(|a| a.as_str()) else {
        return fail(
            format!("the reaper function {function} reports no FunctionArn"),
            evidence,
        );
    };
    let rules = auditor.json(
        JsonService::Events,
        &region,
        Some("AWSEvents.ListRuleNamesByTarget"),
        "/",
        Some(serde_json::json!({ "TargetArn": function_arn })),
    );
    evidence.note("events", &rules.url, rules.overridden);
    let names: Vec<String> = match rules.value {
        Ok(v) => v
            .get("RuleNames")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        Err(e) => {
            return fail(
                format!("the reaper's schedule could not be read: {e}"),
                evidence,
            );
        }
    };
    let mut details = Vec::new();
    for name in &names {
        let rule = auditor.json(
            JsonService::Events,
            &region,
            Some("AWSEvents.DescribeRule"),
            "/",
            Some(serde_json::json!({ "Name": name })),
        );
        evidence.note("events", &rule.url, rule.overridden);
        let Ok(rule) = rule.value else { continue };
        let schedule = rule.get("ScheduleExpression").and_then(|s| s.as_str()).unwrap_or("");
        let rule_state = rule.get("State").and_then(|s| s.as_str()).unwrap_or("");
        details.push(format!("rule {name}: {schedule} ({rule_state})"));
        if rule_state == "ENABLED"
            && rate_minutes(schedule).is_some_and(|m| m <= params.reaper_period_minutes)
        {
            return result(
                ID,
                REQ,
                Verdict::Pass,
                format!(
                    "the reaper {function} runs on {schedule}, within reaper.period ({} minutes)",
                    params.reaper_period_minutes
                ),
                details,
                None,
                evidence,
            );
        }
    }
    let mut r = fail(
        format!(
            "the reaper {function} has no enabled rate() schedule of at most reaper.period ({} \
             minutes)",
            params.reaper_period_minutes
        ),
        evidence,
    );
    r.details = details;
    r
}

fn check_budget(
    auditor: &Auditor,
    params: &DoctorParameters,
    account: Option<&str>,
    role_name: Option<&str>,
    caller: &Answer<String>,
) -> CheckResult {
    const ID: &str = "budget";
    const REQ: &str = "AWC-AREQ5 L4";
    let mut evidence = Evidence::local();
    evidence.note("sts", &caller.url, caller.overridden);
    let fail = |summary: String, details: Vec<String>, evidence: Evidence| {
        result(
            ID,
            REQ,
            Verdict::Fail,
            summary,
            details,
            Some(
                "create a monthly budget at budget.cap with an automatic action at 100 percent \
                  that attaches the deny-create policy to the provisioner (the reference module's \
                  budget.tf), and set [cloud.aws.budget] name and cap",
            ),
            evidence,
        )
    };
    let Some(name) = &params.budget_name else {
        return fail(
            "no budget is configured ([cloud.aws.budget] name)".into(),
            Vec::new(),
            evidence,
        );
    };
    let Some(account) = account else {
        return fail(
            format!(
                "the account could not be read: {}",
                caller.value.as_ref().err().cloned().unwrap_or_default()
            ),
            Vec::new(),
            evidence,
        );
    };
    let body = serde_json::json!({ "AccountId": account, "BudgetName": name });
    let budget = auditor.json(
        JsonService::Budgets,
        "us-east-1",
        Some("AWSBudgetServiceGateway.DescribeBudget"),
        "/",
        Some(body.clone()),
    );
    evidence.note("budgets", &budget.url, budget.overridden);
    let budget = match budget.value {
        Ok(v) => v.get("Budget").cloned().unwrap_or(serde_json::Value::Null),
        Err(e) => {
            return fail(
                format!("the budget {name} was not found: {e}"),
                Vec::new(),
                evidence,
            );
        }
    };
    let amount = budget
        .pointer("/BudgetLimit/Amount")
        .and_then(|a| a.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| a.as_f64()));
    let unit = budget.pointer("/BudgetLimit/Unit").and_then(|u| u.as_str()).unwrap_or("");
    let time_unit = budget.get("TimeUnit").and_then(|t| t.as_str()).unwrap_or("");
    let mut details = vec![format!(
        "budget {name}: {} {unit} {time_unit}",
        amount.map(|a| a.to_string()).unwrap_or_else(|| "?".into())
    )];
    if time_unit != "MONTHLY" {
        return fail(
            format!("the budget {name} is not monthly ({time_unit})"),
            details,
            evidence,
        );
    }
    if unit != params.budget_currency {
        return fail(
            format!(
                "the budget {name} is in {unit}, not budget.currency {}",
                params.budget_currency
            ),
            details,
            evidence,
        );
    }
    if let (Some(cap), Some(amount)) = (params.budget_cap, amount) {
        if amount > cap {
            return fail(
                format!("the budget {name}'s limit {amount} exceeds budget.cap {cap}"),
                details,
                evidence,
            );
        }
    }
    let actions = auditor.json(
        JsonService::Budgets,
        "us-east-1",
        Some("AWSBudgetServiceGateway.DescribeBudgetActionsForBudget"),
        "/",
        Some(body),
    );
    evidence.note("budgets", &actions.url, actions.overridden);
    let actions = match actions.value {
        Ok(v) => v.get("Actions").and_then(|a| a.as_array()).cloned().unwrap_or_default(),
        Err(e) => {
            return fail(
                format!("the budget's actions could not be read: {e}"),
                details,
                evidence,
            );
        }
    };
    let qualifies = |a: &serde_json::Value| {
        let threshold = a.pointer("/ActionThreshold/ActionThresholdValue").and_then(|v| v.as_f64());
        let kind = a.pointer("/ActionThreshold/ActionThresholdType").and_then(|v| v.as_str());
        let within = match (kind, threshold) {
            (Some("PERCENTAGE"), Some(t)) => t <= 100.0,
            (Some("ABSOLUTE_VALUE"), Some(t)) => amount.is_some_and(|amount| t <= amount),
            _ => false,
        };
        let roles: Vec<&str> = a
            .pointer("/Definition/IamActionDefinition/Roles")
            .and_then(|r| r.as_array())
            .map(|r| r.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        a.get("ActionType").and_then(|t| t.as_str()) == Some("APPLY_IAM_POLICY")
            && a.get("ApprovalModel").and_then(|t| t.as_str()) == Some("AUTOMATIC")
            && within
            && role_name.is_none_or(|r| roles.contains(&r))
    };
    for a in &actions {
        details.push(format!(
            "action {}: {} {} at {} {}",
            a.get("ActionId").and_then(|v| v.as_str()).unwrap_or("?"),
            a.get("ActionType").and_then(|v| v.as_str()).unwrap_or("?"),
            a.get("ApprovalModel").and_then(|v| v.as_str()).unwrap_or("?"),
            a.pointer("/ActionThreshold/ActionThresholdValue")
                .map(|v| v.to_string())
                .unwrap_or_default(),
            a.pointer("/ActionThreshold/ActionThresholdType")
                .and_then(|v| v.as_str())
                .unwrap_or("?"),
        ));
    }
    if actions.iter().any(qualifies) {
        result(
            ID,
            REQ,
            Verdict::Pass,
            format!(
                "the budget {name} has an automatic action that applies the deny policy to the provisioner at the cap"
            ),
            details,
            None,
            evidence,
        )
    } else {
        fail(
            format!(
                "the budget {name} has no automatic APPLY_IAM_POLICY action at or below the cap \
                 on the provisioner role{}",
                role_name.map(|r| format!(" ({r})")).unwrap_or_default()
            ),
            details,
            evidence,
        )
    }
}

fn check_limits(
    adapter: &AwsEc2Orchestrator,
    auditor: &Auditor,
    limits: &crate::aws_tags::AwsLimits,
) -> CheckResult {
    const ID: &str = "limits";
    const REQ: &str = "AWC-AREQ5 L5";
    let mut evidence = Evidence::local();
    note_ec2(&mut evidence, adapter);
    let usage = match adapter.limit_usage() {
        Ok(u) => u,
        Err(e) => {
            return result(
                ID,
                REQ,
                Verdict::Fail,
                format!("the account's managed instances could not be counted: {e}"),
                Vec::new(),
                Some("the provisioner needs ec2:DescribeInstances and ec2:DescribeInstanceTypes"),
                evidence,
            );
        }
    };
    let region = limits.regions.first().cloned().unwrap_or_else(|| "us-east-1".into());
    let quota = auditor.json(
        JsonService::ServiceQuotas,
        &region,
        Some("ServiceQuotasV20190624.GetServiceQuota"),
        "/",
        Some(serde_json::json!({ "ServiceCode": "ec2", "QuotaCode": STANDARD_VCPU_QUOTA_CODE })),
    );
    evidence.note("servicequotas", &quota.url, quota.overridden);
    let quota_line = match quota.value {
        Ok(v) => format!(
            "EC2 quota {STANDARD_VCPU_QUOTA_CODE} (running on-demand standard vCPUs) in {region}: {}",
            v.pointer("/Quota/Value").map(|q| q.to_string()).unwrap_or_else(|| "?".into())
        ),
        Err(e) => format!("EC2 quota {STANDARD_VCPU_QUOTA_CODE} could not be read: {e}"),
    };
    let details = vec![
        format!(
            "limits.instances {}: {} managed instances now ({})",
            usage.max_instances,
            usage.instance_count(),
            usage
                .instances
                .iter()
                .map(|i| i.instance_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        format!(
            "limits.vcpus {}: {} vCPUs now",
            usage.max_vcpus,
            usage.vcpu_count()
        ),
        quota_line,
    ];
    let over = usage.instance_count() > u64::from(usage.max_instances)
        || usage.vcpu_count() > u64::from(usage.max_vcpus);
    result(
        ID,
        REQ,
        if over { Verdict::Fail } else { Verdict::Pass },
        if over {
            "the account holds more managed instances or vCPUs than the limits".to_string()
        } else {
            format!(
                "{} of {} instances and {} of {} vCPUs in use",
                usage.instance_count(),
                usage.max_instances,
                usage.vcpu_count(),
                usage.max_vcpus
            )
        },
        details,
        over.then_some("tear down or reap the instances past the limit (`ah cloud aws reap`)"),
        evidence,
    )
}

fn note_ec2(evidence: &mut Evidence, adapter: &AwsEc2Orchestrator) {
    match &adapter.config().endpoint_override {
        Some(url) => evidence.note("ec2", url, true),
        None => evidence.note("ec2", "https://ec2.<region>.amazonaws.com", false),
    }
}

fn check_network(adapter: &AwsEc2Orchestrator) -> CheckResult {
    const ID: &str = "network";
    const REQ: &str = "network.mode";
    let config = adapter.config();
    let mut evidence = Evidence::local();
    note_ec2(&mut evidence, adapter);
    let ingress = format!(
        "network.ingress: {}",
        if config.network.ingress.is_empty() {
            "none (the per-run group admits nothing; plain base launches are refused)".to_string()
        } else {
            config.network.ingress.join(", ")
        }
    );
    let (mode, call) = if let Some(subnet) = &config.launch.subnet_id {
        (
            "given subnet",
            adapter.query(
                "DescribeSubnets",
                vec![("SubnetId.1".into(), subnet.clone())],
            ),
        )
    } else {
        (
            "default-vpc",
            adapter.query(
                "DescribeVpcs",
                vec![
                    ("Filter.1.Name".into(), "isDefault".into()),
                    ("Filter.1.Value.1".into(), "true".into()),
                ],
            ),
        )
    };
    let mut details = vec![ingress];
    if !config.launch.security_group_ids.is_empty() {
        details.push(format!(
            "network.mode given: security groups {}",
            config.launch.security_group_ids.join(", ")
        ));
    }
    match call.map(|body| crate::aws::xml_element_text(&body, "vpcId")) {
        Ok(Some(vpc)) => result(
            ID,
            REQ,
            Verdict::Pass,
            format!("{mode}: launches go into {vpc}"),
            details,
            None,
            evidence,
        ),
        Ok(None) => result(
            ID,
            REQ,
            Verdict::Fail,
            format!("{mode}: no VPC was found for the launches"),
            details,
            Some("set [cloud.aws] subnet-id, or create the region's default VPC"),
            evidence,
        ),
        Err(e) => result(
            ID,
            REQ,
            Verdict::Fail,
            format!("{mode}: the network could not be read: {e}"),
            details,
            None,
            evidence,
        ),
    }
}

/// AWC-AREQ5 L1's known gap: the `ah:managed` images and snapshots, which
/// the ledger does not hold. Listed with the audit's own listing
/// ([`AwsEc2Orchestrator::collect_managed`], every region of `[cloud.aws.limits]
/// regions`, `Owner=self`) and judged by its expiry rule
/// ([`crate::aws_audit::assess`]: the deadline tag, capped at the creation
/// time plus `limits.max_deadline`) with the grace set to `reaper.period`
/// plus `reaper.grace`, so one fails the check exactly when it outlived the
/// bound of AWC-AREQ5. One with neither a valid deadline tag nor a creation
/// time is unreapable and fails it too: nothing bounds its lifetime.
fn check_managed_images(adapter: &AwsEc2Orchestrator, params: &DoctorParameters) -> CheckResult {
    use crate::aws_audit::{AuditPolicy, Expiry, assess};
    const ID: &str = "managed-images";
    const REQ: &str = "AWC-AREQ5 L1";
    const KINDS: [&str; 2] = ["image", "snapshot"];
    let mut evidence = Evidence::local();
    note_ec2(&mut evidence, adapter);
    let beyond = Duration::from_secs(
        (params.reaper_period_minutes + params.reaper_grace_minutes).saturating_mul(60),
    );
    let policy = AuditPolicy::for_adapter(adapter, beyond);
    let mut listed = Vec::new();
    for region in &policy.regions {
        match adapter.collect_managed(region, &policy.tag_prefix, None) {
            Ok(found) => {
                listed.extend(found.into_iter().filter(|r| KINDS.contains(&r.kind.as_str())))
            }
            Err(e) => {
                return result(
                    ID,
                    REQ,
                    Verdict::Fail,
                    format!(
                        "the managed images and snapshots could not be listed in {}: {} ({})",
                        e.region, e.error, e.kind
                    ),
                    Vec::new(),
                    Some("the provisioner needs the audit's describe calls (`ah cloud aws audit`)"),
                    evidence,
                );
            }
        }
    }
    let now = Utc::now();
    let mut beyond_bound = Vec::new();
    let details: Vec<String> = listed
        .iter()
        .map(|r| {
            let judged = assess(r, &policy, now);
            let past = matches!(judged.expiry, Expiry::Expired | Expiry::Unreapable);
            if past {
                beyond_bound.push(format!("{} {}", r.kind, r.id));
            }
            format!(
                "{} {} in {} (run {}, effective deadline {}){}",
                r.kind,
                r.id,
                r.region,
                r.tags
                    .get(&format!(
                        "{}{}",
                        policy.tag_prefix,
                        crate::aws_tags::RUN_TAG
                    ))
                    .map(String::as_str)
                    .unwrap_or("-"),
                judged
                    .effective_deadline
                    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    .unwrap_or_else(|| "-".into()),
                match judged.expiry {
                    Expiry::Expired => ": past its deadline plus the reaper's period and grace",
                    Expiry::Unreapable => ": no valid deadline tag and no creation time",
                    _ => "",
                }
            )
        })
        .collect();
    if beyond_bound.is_empty() {
        result(
            ID,
            REQ,
            Verdict::Pass,
            format!(
                "{} managed images and snapshots in {}, none past the bound",
                listed.len(),
                policy.regions.join(", ")
            ),
            details,
            None,
            evidence,
        )
    } else {
        result(
            ID,
            REQ,
            Verdict::Fail,
            format!("these outlived the bound: {}", beyond_bound.join(", ")),
            details,
            Some(
                "the reaper does not remove them: check it, then `ah cloud aws reap --all-expired`",
            ),
            evidence,
        )
    }
}

// ---------------------------------------------------------------------------
// The canary
// ---------------------------------------------------------------------------

/// The canary (AWC-AREQ6): a contract launch through the adapter, in a run
/// of its own, of the first type of `[cloud.aws.limits] instance-types` on
/// the plain base image, with a 15-minute deadline and every layer of the
/// contract (the tags, terminate-on-shutdown, the guest's dead-man). Once
/// EC2 reports the instance with its deadline tag, the doctor tears the run
/// down itself (the ledger's `teardown_run`) and verifies by the run tag that
/// nothing remains (`verify_run_teardown`). It passes when both hold; were
/// the doctor to vanish mid-way, the dead-man and the reaper remove the
/// instance at its deadline. The reaper's own removal of an abandoned run on
/// a real account is the proof run's (AWP6).
fn run_canary(
    adapter: &AwsEc2Orchestrator,
    _params: &DoctorParameters,
    options: &CanaryOptions,
) -> CheckResult {
    const ID: &str = "canary";
    const REQ: &str = "AWC-AREQ6";
    let mut evidence = Evidence::local();
    note_ec2(&mut evidence, adapter);
    let fail = |summary: String, details: Vec<String>, evidence: Evidence| {
        result(
            ID,
            REQ,
            Verdict::Fail,
            summary,
            details,
            Some(
                "read the canary's details; anything it names as remaining is tagged and removed by the reaper at its deadline, or by `ah cloud aws reap`",
            ),
            evidence,
        )
    };
    if !adapter.mints_sessions() {
        return fail(
            "the canary needs a contract session".into(),
            Vec::new(),
            evidence,
        );
    }
    let run_id = format!(
        "doctor-canary-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let context = match AwsSessionContext::new(run_id.clone(), run_id.clone()) {
        Ok(c) => c,
        Err(e) => return fail(format!("the canary's run: {e}"), Vec::new(), evidence),
    };
    let launch = match chrono::Duration::from_std(options.deadline_after)
        .map_err(|e| VmError::OperationFailed(e.to_string()))
        .and_then(|after| adapter.for_launch(context)?.with_deadline(Utc::now() + after))
    {
        Ok(l) => l.for_doctor_canary(),
        Err(e) => return fail(format!("the canary's adapter: {e}"), Vec::new(), evidence),
    };
    let created = (|| -> Result<String, VmError> {
        let image = launch.resolve_plain_base_image(&AwsLaunchOptions::default())?;
        let opts = VmCreateOptions {
            name: Some("ah-doctor-canary"),
            image: &image.image_id,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        launch.create_vm_with_user_data(
            &opts,
            &crate::UserDataLaunch {
                user_data: "#!/bin/sh\ntrue\n".into(),
                flavor: adapter.config().limits.instance_types.first().cloned(),
                terminate_on_guest_shutdown: true,
            },
            &BTreeMap::new(),
            &run_id,
        )
    })();
    let mut details = vec![format!("run {run_id}")];
    let confirmed = match &created {
        Ok(id) => {
            details.push(format!("launched {id}"));
            let prefix = &adapter.config().credential.tag_prefix;
            match launch.describe_instances(vec![("InstanceId.1".into(), id.clone())]) {
                Ok(found) => match found.iter().find(|i| &i.instance_id == id) {
                    Some(i) => {
                        let deadline = i.tags.get(&format!("{prefix}deadline")).cloned();
                        details.push(format!(
                            "EC2 reports it {} with deadline {}",
                            i.state,
                            deadline.as_deref().unwrap_or("-")
                        ));
                        deadline.is_some()
                    }
                    None => false,
                },
                Err(e) => {
                    details.push(format!("describe failed: {e}"));
                    false
                }
            }
        }
        Err(e) => {
            details.push(format!("the launch failed: {e}"));
            false
        }
    };
    // The canary's own teardown, whatever happened above: the ledger holds
    // what the launch created.
    let known: Vec<String> = created.iter().cloned().collect();
    let teardown = launch.teardown_run(&known);
    details.push(format!("teardown: {teardown:?}"));
    let verified = launch.verify_run_teardown(&options.teardown);
    details.push(format!("verification: {verified:?}"));
    let clean = teardown.as_ref().is_ok_and(|t| t.succeeded())
        && verified.as_ref().is_some_and(|r| r.verified);
    if created.is_ok() && confirmed && clean {
        result(
            ID,
            REQ,
            Verdict::Pass,
            "the canary launched with its deadline and dead-man and was torn down, nothing remaining",
            details,
            None,
            evidence,
        )
    } else if !clean {
        fail(
            "the canary's teardown left resources or failed".into(),
            details,
            evidence,
        )
    } else {
        fail(
            "the canary did not launch as the contract requires".into(),
            details,
            evidence,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The API reference's own sample response of `SimulatePrincipalPolicy`
    /// ("Example: Simulating a Policy", copied verbatim from
    /// <https://docs.aws.amazon.com/IAM/latest/APIReference/API_SimulatePrincipalPolicy.html>):
    /// two `allowed` results and one `implicitDeny`.
    const DOC_EXAMPLE_1: &str = r#"<SimulatePrincipalPolicyResponse xmlns="https://iam.amazonaws.com/doc/2010-05-08/">
  <SimulatePrincipalPolicyResult>
    <IsTruncated>false</IsTruncated>
    <EvaluationResults>
      <member>
        <MatchedStatements>
          <member>
            <SourcePolicyId>PolicyInputList.1</SourcePolicyId>
            <EndPosition>
              <Column>4</Column>
              <Line>7</Line>
            </EndPosition>
            <StartPosition>
              <Column>16</Column>
              <Line>3</Line>
            </StartPosition>
          </member>
        </MatchedStatements>
        <MissingContextValues/>
        <EvalResourceName>arn:aws:s3:::my-test-bucket</EvalResourceName>
        <EvalDecision>allowed</EvalDecision>
        <EvalActionName>s3:PutObject</EvalActionName>
      </member>
      <member>
        <MatchedStatements>
          <member>
            <SourcePolicyId>AmazonS3ReadOnlyAccess</SourcePolicyId>
            <EndPosition>
              <Column>6</Column>
              <Line>11</Line>
            </EndPosition>
            <StartPosition>
              <Column>17</Column>
              <Line>3</Line>
            </StartPosition>
          </member>
        </MatchedStatements>
        <MissingContextValues/>
        <EvalResourceName>arn:aws:s3:::my-test-bucket</EvalResourceName>
        <EvalDecision>allowed</EvalDecision>
        <EvalActionName>s3:GetObject</EvalActionName>
      </member>
      <member>
        <MatchedStatements/>
        <MissingContextValues/>
        <EvalResourceName>arn:aws:s3:::my-test-bucket</EvalResourceName>
        <EvalDecision>implicitDeny</EvalDecision>
        <EvalActionName>s3:DeleteObject</EvalActionName>
      </member>
    </EvaluationResults>
  </SimulatePrincipalPolicyResult>
  <ResponseMetadata>
    <RequestId>004d7059-4c14-11e5-b121-bd8c7EXAMPLE</RequestId>
  </ResponseMetadata>
</SimulatePrincipalPolicyResponse>"#;

    #[test]
    fn parses_the_api_references_simulator_example() {
        let (results, marker) = parse_simulation_response(DOC_EXAMPLE_1).unwrap();
        assert_eq!(marker, None);
        let got: Vec<(&str, &str)> =
            results.iter().map(|r| (r.action.as_str(), r.decision.as_str())).collect();
        assert_eq!(
            got,
            [
                ("s3:PutObject", "allowed"),
                ("s3:GetObject", "allowed"),
                ("s3:DeleteObject", "implicitDeny")
            ]
        );
    }

    #[test]
    fn a_nested_resource_specific_result_is_not_a_result() {
        // The shape of the API reference's "Cross-Account Simulation"
        // example: the member's own decision is implicitDeny, and a nested
        // ResourceSpecificResults member carries EvalResourceDecision.
        let xml = "<SimulatePrincipalPolicyResponse><SimulatePrincipalPolicyResult>\
            <IsTruncated>true</IsTruncated><Marker>m1</Marker><EvaluationResults><member>\
            <EvalDecisionDetails><entry><key>IAM Policy</key><value>implicitDeny</value></entry>\
            </EvalDecisionDetails><MatchedStatements/><MissingContextValues/>\
            <EvalResourceName>arn:aws:s3:::mary/Test</EvalResourceName>\
            <EvalDecision>implicitDeny</EvalDecision><EvalActionName>s3:PutObject</EvalActionName>\
            <ResourceSpecificResults><member><EvalResourceDecision>allowed</EvalResourceDecision>\
            <EvalResourceName>arn:aws:s3:::mary/Test</EvalResourceName></member>\
            </ResourceSpecificResults></member></EvaluationResults>\
            </SimulatePrincipalPolicyResult></SimulatePrincipalPolicyResponse>";
        let (results, marker) = parse_simulation_response(xml).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].decision, "implicitDeny");
        assert_eq!(marker.as_deref(), Some("m1"));
    }

    #[test]
    fn probes_expand_over_the_regions_and_types_the_allowlists_do_not_hold() {
        let values = ProbeValues {
            account: "123456789012".into(),
            region: "us-east-1".into(),
            prefix: "ah:".into(),
            role_arn: "arn:aws:iam::123456789012:role/p".into(),
            allowed_type: "t3.small".into(),
            deadline: "2030-01-01T00:00:00Z".into(),
        };
        let probes = doctor_probes(
            &values,
            &["us-east-1".into(), "us-west-2".into()],
            &["t3.small".into()],
        )
        .unwrap();
        let regions: Vec<&str> = probes
            .iter()
            .filter_map(|p| p.id.strip_prefix("launch-in-another-region:"))
            .collect();
        assert!(!regions.contains(&"us-east-1") && !regions.contains(&"us-west-2"));
        assert!(regions.contains(&"eu-west-1"));
        let iam = probes.iter().find(|p| p.id == "iam-widen-the-own-role").unwrap();
        assert_eq!(iam.resource, values.role_arn);
        assert!(iam.context.is_empty(), "an empty context value is left out");
        let launch = probes.iter().find(|p| p.id == "launch-with-every-tag").unwrap();
        assert!(launch.expect_allowed);
        assert!(launch.context.iter().any(|(k, _)| k == "aws:RequestTag/ah:deadline"));
        let params = simulation_params(&values.role_arn, launch);
        assert!(params.contains(&("PolicySourceArn".into(), values.role_arn.clone())));
        assert!(params.iter().any(|(k, v)| k.ends_with("ContextKeyType") && v == "stringList"));
    }

    #[test]
    fn doctor_parameters_read_the_reference_modules_keys_and_refuse_unknown_ones() {
        let params = DoctorParameters::from_config_table(&serde_json::json!({
            "reaper": {"function-name": "ah-reaper", "period-minutes": 10, "grace_minutes": 5},
            "budget": {"name": "ah-sessions", "cap": 10},
            "boundary": {"arn": "arn:aws:iam::1:policy/b"},
            "doctor": {"max-age-days": 3},
        }))
        .unwrap();
        assert_eq!(params.reaper_function.as_deref(), Some("ah-reaper"));
        assert_eq!(params.budget_cap, Some(10.0));
        assert_eq!(params.max_age, Duration::from_secs(3 * 86_400));
        let err =
            DoctorParameters::from_config_table(&serde_json::json!({"reaper": {"period": 1}}))
                .unwrap_err();
        assert!(err.contains("cloud.aws.reaper.period"), "{err}");
    }

    #[test]
    fn role_names_come_from_role_and_session_arns() {
        assert_eq!(
            role_name_of("arn:aws:iam::1:role/agent-harbor/p").as_deref(),
            Some("p")
        );
        assert_eq!(
            role_name_of("arn:aws:sts::1:assumed-role/p/ah-s").as_deref(),
            Some("p")
        );
        assert_eq!(role_name_of("arn:aws:iam::1:user/u"), None);
    }

    #[test]
    fn rate_schedules_are_read_in_minutes() {
        assert_eq!(rate_minutes("rate(10 minutes)"), Some(10));
        assert_eq!(rate_minutes("rate(1 hour)"), Some(60));
        assert_eq!(rate_minutes("cron(0/10 * * * ? *)"), None);
    }
}
