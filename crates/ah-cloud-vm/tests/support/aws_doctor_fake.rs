// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recording account the `ah cloud aws doctor` tests check: one endpoint
//! that answers, as the operator's (auditor's) identity sees them, IAM
//! (`GetRole`, `SimulatePrincipalPolicy`), STS (`GetCallerIdentity`), Lambda
//! (`GetFunction`), EventBridge (`ListRuleNamesByTarget`, `DescribeRule`),
//! Budgets (`DescribeBudget`, `DescribeBudgetActionsForBudget`) and Service
//! Quotas (`GetServiceQuota`), from an [`AccountState`] a test sets.
//!
//! A stand-in (`allowed_mocks`): these calls need an AWS account, and this
//! campaign touches none before the proof run (AWC-AREQ10). Every request's
//! SigV4 signature is verified against the shared key store, as AWS would.
//!
//! The simulator's answers are the files in `tests/fixtures/aws_doctor/`.
//! Two follow the API reference's sample responses
//! (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_SimulatePrincipalPolicy.html>,
//! "Example: Simulating a Policy" and "Example: Same-Account Simulation"):
//! `allowed` is example 1's first member with example 2's
//! `PermissionsBoundaryDecisionDetail`; `implicitDeny` is example 1's third
//! member. `explicitDeny` is constructed by hand, because the reference has
//! no sample of it: the same member shape with the third value the
//! `EvaluationResult` reference documents
//! (<https://docs.aws.amazon.com/IAM/latest/APIReference/API_EvaluationResult.html>)
//! and example 3's `AllowedByPermissionsBoundary` false. Only `{action}`,
//! `{resource}`, `{policy}` and `{request}` are filled in. The decision
//! itself comes from the account's rules ([`decide`]), which model the
//! reference policies (the conforming account's decisions are the probes'
//! `expect`, which
//! `aws_doctor_reference_policies.py` checks against those policies with an
//! independent evaluator).
//!
//! Other answers follow the API references' response shapes:
//! <https://docs.aws.amazon.com/IAM/latest/APIReference/API_GetRole.html>,
//! <https://docs.aws.amazon.com/lambda/latest/api/API_GetFunction.html>,
//! <https://docs.aws.amazon.com/eventbridge/latest/APIReference/API_DescribeRule.html>,
//! <https://docs.aws.amazon.com/aws-cost-management/latest/APIReference/API_budgets_DescribeBudget.html>,
//! <https://docs.aws.amazon.com/aws-cost-management/latest/APIReference/API_budgets_DescribeBudgetActionsForBudget.html>,
//! <https://docs.aws.amazon.com/servicequotas/2019-06-24/apireference/API_GetServiceQuota.html>.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_cloud_vm::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
};

use crate::support::aws_fakes::KeyStore;
use crate::support::parse_form;

pub const ACCOUNT: &str = "123456789012";
pub const ROLE_NAME: &str = "ah-provisioner";
pub const ROLE_ARN: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
pub const BOUNDARY_ARN: &str = "arn:aws:iam::123456789012:policy/ah-provisioner-boundary";
pub const REAPER: &str = "ah-reaper";
pub const BUDGET: &str = "ah-sessions";

const ALLOWED_XML: &str =
    include_str!("../fixtures/aws_doctor/simulate_principal_policy_allowed.xml");
const IMPLICIT_DENY_XML: &str =
    include_str!("../fixtures/aws_doctor/simulate_principal_policy_implicit_deny.xml");
// Built from the documented `EvaluationResult` shape: the reference has no explicitDeny sample.
const EXPLICIT_DENY_XML: &str =
    include_str!("../fixtures/aws_doctor/simulate_principal_policy_explicit_deny.xml");

/// The account as the doctor reads it. [`AccountState::conforming`] is the
/// reference module's account; each wrong account a test builds changes one
/// field.
#[derive(Debug, Clone)]
pub struct AccountState {
    /// The provisioner may act in IAM and Organizations.
    pub provisioner_touches_iam: bool,
    /// A create must carry the deadline tag.
    pub deadline_tag_required: bool,
    /// A region the account admits besides `us-east-1`.
    pub extra_region: Option<String>,
    /// The account admits any instance type.
    pub unbounded_instance_types: bool,
    /// The reaper's function exists.
    pub reaper: bool,
    /// The reaper's schedule.
    pub reaper_schedule: String,
    /// The budget has its automatic deny action.
    pub budget_action: bool,
    /// The provisioner role's boundary.
    pub boundary: Option<String>,
}

impl AccountState {
    /// The conforming account.
    pub fn conforming() -> Self {
        Self {
            provisioner_touches_iam: false,
            deadline_tag_required: true,
            extra_region: None,
            unbounded_instance_types: false,
            reaper: true,
            reaper_schedule: "rate(10 minutes)".into(),
            budget_action: true,
            boundary: Some(BOUNDARY_ARN.into()),
        }
    }
}

/// The recording account.
pub struct DoctorAccountFake {
    /// The endpoint.
    pub server: MockServer,
    state: Arc<Mutex<AccountState>>,
    /// Every `(action, resource, decision)` the simulator answered.
    simulated: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl DoctorAccountFake {
    /// Start it for `state`, accepting the signers in `keys`.
    pub fn start(keys: KeyStore, state: AccountState) -> Self {
        let server = MockServer::start();
        let state = Arc::new(Mutex::new(state));
        let simulated = Arc::new(Mutex::new(Vec::new()));
        let (s, sim, base) = (state.clone(), simulated.clone(), server.base_url.clone());
        server.route(Method::Any, "/", move |req: &CapturedRequest| {
            handle(&s.lock().unwrap(), &sim, &keys, &base, req)
        });
        Self {
            server,
            state,
            simulated,
        }
    }

    /// The endpoint URL.
    pub fn url(&self) -> &str {
        &self.server.base_url
    }

    /// Every simulator answer so far.
    pub fn simulated(&self) -> Vec<(String, String, String)> {
        self.simulated.lock().unwrap().clone()
    }

    /// The requests received.
    pub fn requests(&self) -> Vec<CapturedRequest> {
        self.server.captured()
    }

    /// Every action received, as `<service>:<Action>` (IAM's signing name
    /// for IAM, `sts` for `GetCallerIdentity`, the JSON target's operation
    /// for Budgets, EventBridge and Service Quotas, `lambda:GetFunction` for
    /// Lambda's `GET`), in order.
    pub fn operator_actions(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|req| {
                if req.method == Method::Get {
                    return "lambda:GetFunction".to_string();
                }
                if let Some(target) = req.headers.get("x-amz-target") {
                    let (prefix, op) = target.split_once('.').unwrap_or((target, ""));
                    let service = match prefix {
                        "AWSBudgetServiceGateway" => "budgets",
                        "AWSEvents" => "events",
                        "ServiceQuotasV20190624" => "servicequotas",
                        other => other,
                    };
                    return format!("{service}:{op}");
                }
                let action = parse_form(&req.body).get("Action").cloned().unwrap_or_default();
                let service = if action == "GetCallerIdentity" {
                    "sts"
                } else {
                    "iam"
                };
                format!("{service}:{action}")
            })
            .collect()
    }
}

fn json(status: u16, value: serde_json::Value) -> CannedResponse {
    CannedResponse {
        status,
        body: value.to_string(),
        content_type: "application/x-amz-json-1.1",
    }
}

fn xml(status: u16, body: String) -> CannedResponse {
    CannedResponse {
        status,
        body,
        content_type: "text/xml",
    }
}

/// Verify a request's SigV4 signature for `service`: the method, the path,
/// `Host` and, when sent, `Content-Type` and `X-Amz-Target`, as the doctor
/// signs them.
fn verify(req: &CapturedRequest, service: &str, keys: &KeyStore, base: &str) -> Result<(), String> {
    let auth = req.headers.get("authorization").ok_or("no Authorization header")?;
    let credential = auth
        .split("Credential=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .ok_or("no Credential")?;
    let parts: Vec<&str> = credential.split('/').collect();
    let (key_id, region, scope_service) = (parts[0], parts[2], parts[3]);
    if scope_service != service {
        return Err(format!("signed for `{scope_service}`, not `{service}`"));
    }
    let record = keys
        .lock()
        .unwrap()
        .get(key_id)
        .cloned()
        .ok_or_else(|| format!("unknown access key id {key_id}"))?;
    if req.headers.get("x-amz-security-token").cloned() != record.token {
        return Err("the session token does not match".into());
    }
    let time = chrono::NaiveDateTime::parse_from_str(
        req.headers.get("x-amz-date").ok_or("no X-Amz-Date")?,
        "%Y%m%dT%H%M%SZ",
    )
    .map_err(|e| e.to_string())?
    .and_utc();
    let mut headers = vec![(
        "Host".to_string(),
        base.trim_start_matches("http://").to_string(),
    )];
    for name in ["content-type", "x-amz-target"] {
        if let Some(v) = req.headers.get(name) {
            headers.push((name.to_string(), v.clone()));
        }
    }
    let method = match req.method {
        Method::Get => "GET",
        _ => "POST",
    };
    let out = ah_cloud_vm::sigv4::sign(
        &SignableRequest {
            method: method.into(),
            path: req.uri.clone(),
            headers,
            body: req.body.clone(),
        },
        &SigningParams {
            credentials: SigningCredentials {
                access_key_id: key_id,
                secret_access_key: &record.secret,
                session_token: record.token.as_deref(),
            },
            region,
            service,
            time,
            normalize_path: true,
            sign_body: true,
            token_placement: SessionTokenPlacement::Signed,
            location: SignatureLocation::Headers,
        },
    );
    if out.authorization() == Some(auth.as_str()) {
        Ok(())
    } else {
        Err(format!("the signature of {key_id} does not verify"))
    }
}

/// The simulator's decision for one request under `state`: the reference
/// policies' rules (the identity policy grants tagged creates in the allowed
/// regions and types and changes of managed resources; the boundary denies
/// other regions, other types and a create without a well-formed deadline;
/// nothing grants IAM or Organizations).
pub fn decide(
    state: &AccountState,
    action: &str,
    context: &BTreeMap<String, String>,
) -> &'static str {
    let ctx = |k: &str| context.get(k).map(String::as_str);
    if action.starts_with("iam:") || action.starts_with("organizations:") {
        return if state.provisioner_touches_iam {
            "allowed"
        } else {
            "implicitDeny"
        };
    }
    match action {
        "ec2:TerminateInstances" => {
            if ctx("aws:ResourceTag/ah:managed") == Some("true") {
                "allowed"
            } else {
                "implicitDeny"
            }
        }
        "ec2:RunInstances" => {
            let region = ctx("aws:RequestedRegion").unwrap_or_default();
            if region != "us-east-1" && state.extra_region.as_deref() != Some(region) {
                return "explicitDeny";
            }
            let itype = ctx("ec2:InstanceType").unwrap_or_default();
            if !state.unbounded_instance_types && !["t3.small", "t3.medium"].contains(&itype) {
                return "explicitDeny";
            }
            if state.deadline_tag_required && ctx("aws:RequestTag/ah:deadline").is_none() {
                return "explicitDeny";
            }
            let tagged = ctx("aws:RequestTag/ah:managed") == Some("true")
                && ["run", "session", "owner"]
                    .iter()
                    .all(|t| ctx(&format!("aws:RequestTag/ah:{t}")).is_some());
            if tagged { "allowed" } else { "implicitDeny" }
        }
        _ => "implicitDeny",
    }
}

fn simulate(
    state: &AccountState,
    simulated: &Mutex<Vec<(String, String, String)>>,
    form: &BTreeMap<String, String>,
) -> CannedResponse {
    if form.get("PolicySourceArn").map(String::as_str) != Some(ROLE_ARN) {
        return iam_error(
            404,
            "NoSuchEntity",
            "the policy source is not the provisioner role",
        );
    }
    let action = form.get("ActionNames.member.1").cloned().unwrap_or_default();
    let resource = form.get("ResourceArns.member.1").cloned().unwrap_or_else(|| "*".into());
    let mut context = BTreeMap::new();
    for n in 1.. {
        let Some(key) = form.get(&format!("ContextEntries.member.{n}.ContextKeyName")) else {
            break;
        };
        let value = form
            .get(&format!(
                "ContextEntries.member.{n}.ContextKeyValues.member.1"
            ))
            .cloned()
            .unwrap_or_default();
        context.insert(key.clone(), value);
    }
    let decision = decide(state, &action, &context);
    simulated
        .lock()
        .unwrap()
        .push((action.clone(), resource.clone(), decision.to_string()));
    let template = match decision {
        "allowed" => ALLOWED_XML,
        "explicitDeny" => EXPLICIT_DENY_XML,
        _ => IMPLICIT_DENY_XML,
    };
    xml(
        200,
        template
            .replace("{action}", &action)
            .replace("{resource}", &resource)
            .replace(
                "{policy}",
                if decision == "allowed" {
                    "ah-provisioner"
                } else {
                    "ah-provisioner-boundary"
                },
            )
            .replace("{request}", "4f1d3e2a-doctor-EXAMPLE"),
    )
}

fn iam_error(status: u16, code: &str, message: &str) -> CannedResponse {
    xml(
        status,
        format!(
            "<ErrorResponse xmlns=\"https://iam.amazonaws.com/doc/2010-05-08/\"><Error>\
             <Type>Sender</Type><Code>{code}</Code><Message>{message}</Message></Error>\
             <RequestId>fake</RequestId></ErrorResponse>"
        ),
    )
}

fn handle(
    state: &AccountState,
    simulated: &Mutex<Vec<(String, String, String)>>,
    keys: &KeyStore,
    base: &str,
    req: &CapturedRequest,
) -> CannedResponse {
    // Lambda's REST API.
    if req.method == Method::Get {
        if let Err(e) = verify(req, "lambda", keys, base) {
            return json(403, serde_json::json!({"message": e}));
        }
        let name = req.uri.trim_start_matches("/2015-03-31/functions/");
        if !state.reaper || name != REAPER {
            return json(
                404,
                serde_json::json!({"Type": "User", "__type": "ResourceNotFoundException",
                    "Message": format!("Function not found: {name}")}),
            );
        }
        return json(
            200,
            serde_json::json!({"Configuration": {
                "FunctionName": REAPER,
                "FunctionArn": format!("arn:aws:lambda:us-east-1:{ACCOUNT}:function:{REAPER}"),
                "Runtime": "python3.12",
                "State": "Active",
            }}),
        );
    }
    if let Some(target) = req.headers.get("x-amz-target") {
        let service = if target.starts_with("AWSBudgetServiceGateway.") {
            "budgets"
        } else if target.starts_with("AWSEvents.") {
            "events"
        } else {
            "servicequotas"
        };
        if let Err(e) = verify(req, service, keys, base) {
            return json(
                403,
                serde_json::json!({"__type": "AccessDeniedException", "message": e}),
            );
        }
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let op = target.rsplit('.').next().unwrap_or_default();
        return match op {
            "ListRuleNamesByTarget" => json(
                200,
                serde_json::json!({"RuleNames": if state.reaper { vec!["ah-reaper-schedule"] } else { vec![] }}),
            ),
            "DescribeRule" => json(
                200,
                serde_json::json!({
                    "Name": body["Name"],
                    "Arn": format!("arn:aws:events:us-east-1:{ACCOUNT}:rule/ah-reaper-schedule"),
                    "ScheduleExpression": state.reaper_schedule,
                    "State": "ENABLED",
                }),
            ),
            "DescribeBudget" if body["BudgetName"] == BUDGET && body["AccountId"] == ACCOUNT => {
                json(
                    200,
                    serde_json::json!({"Budget": {
                        "BudgetName": BUDGET,
                        "BudgetLimit": {"Amount": "10.0", "Unit": "USD"},
                        "TimeUnit": "MONTHLY",
                        "BudgetType": "COST",
                    }}),
                )
            }
            "DescribeBudget" => json(
                400,
                serde_json::json!({"__type": "NotFoundException", "Message": "no such budget"}),
            ),
            "DescribeBudgetActionsForBudget" => json(
                200,
                serde_json::json!({"Actions": if state.budget_action { vec![serde_json::json!({
                    "ActionId": "a1b2c3d4-doctor",
                    "BudgetName": BUDGET,
                    "NotificationType": "ACTUAL",
                    "ActionType": "APPLY_IAM_POLICY",
                    "ActionThreshold": {"ActionThresholdValue": 100.0, "ActionThresholdType": "PERCENTAGE"},
                    "Definition": {"IamActionDefinition": {
                        "PolicyArn": format!("arn:aws:iam::{ACCOUNT}:policy/ah-provisioner-deny-create"),
                        "Roles": [ROLE_NAME],
                    }},
                    "ExecutionRoleArn": format!("arn:aws:iam::{ACCOUNT}:role/ah-budget-action"),
                    "ApprovalModel": "AUTOMATIC",
                    "Status": "STANDBY",
                    "Subscribers": [],
                })] } else { vec![] }}),
            ),
            "GetServiceQuota" => json(
                200,
                serde_json::json!({"Quota": {"ServiceCode": "ec2", "QuotaCode": "L-1216C47A",
                    "QuotaName": "Running On-Demand Standard (A, C, D, H, I, M, R, T, Z) instances",
                    "Value": 32.0}}),
            ),
            other => json(
                400,
                serde_json::json!({"__type": "UnknownOperationException", "message": other}),
            ),
        };
    }
    let form = parse_form(&req.body);
    let action = form.get("Action").cloned().unwrap_or_default();
    let service = if action == "GetCallerIdentity" {
        "sts"
    } else {
        "iam"
    };
    if let Err(e) = verify(req, service, keys, base) {
        return iam_error(403, "SignatureDoesNotMatch", &e);
    }
    match action.as_str() {
        "GetCallerIdentity" => xml(
            200,
            format!(
                "<GetCallerIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
                 <GetCallerIdentityResult><Arn>arn:aws:iam::{ACCOUNT}:user/operator</Arn>\
                 <UserId>AIDADOCTOROPERATOR</UserId><Account>{ACCOUNT}</Account>\
                 </GetCallerIdentityResult><ResponseMetadata><RequestId>fake</RequestId>\
                 </ResponseMetadata></GetCallerIdentityResponse>"
            ),
        ),
        "GetRole" if form.get("RoleName").map(String::as_str) == Some(ROLE_NAME) => {
            let boundary = state
                .boundary
                .as_deref()
                .map(|b| {
                    format!(
                        "<PermissionsBoundary><PermissionsBoundaryType>Policy</PermissionsBoundaryType>\
                         <PermissionsBoundaryArn>{b}</PermissionsBoundaryArn></PermissionsBoundary>"
                    )
                })
                .unwrap_or_default();
            xml(
                200,
                format!(
                    "<GetRoleResponse xmlns=\"https://iam.amazonaws.com/doc/2010-05-08/\">\
                     <GetRoleResult><Role><Path>/</Path><RoleName>{ROLE_NAME}</RoleName>\
                     <RoleId>AROADOCTORPROVISIONER</RoleId><Arn>{ROLE_ARN}</Arn>\
                     <CreateDate>2026-11-25T00:00:00Z</CreateDate>{boundary}</Role></GetRoleResult>\
                     <ResponseMetadata><RequestId>fake</RequestId></ResponseMetadata></GetRoleResponse>"
                ),
            )
        }
        "GetRole" => iam_error(404, "NoSuchEntity", "The role cannot be found."),
        "SimulatePrincipalPolicy" => simulate(state, simulated, &form),
        other => iam_error(400, "InvalidAction", other),
    }
}
