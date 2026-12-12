// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah approvals`: enrol a front-end that decides approval requests itself,
//! list and revoke enrolled front-ends, and decide a request as one
//! (`specs/Interactive-Login-Requests.md` APR-AREQ12; `specs/CLI/approvals.md`).
//!
//! A front-end decides with a **decision key** that its platform's key store
//! holds and uses only after confirming the person ([`DecisionKeys`]). The
//! command never holds a key in software: a platform whose key store this
//! build cannot use yet refuses enrolment with a reason that names what is
//! missing ([`platform_decision_keys`]).
//!
//! - `ah approvals front-ends enrol <NAME>`: create the key, then
//!   `POST /api/v1/approval-front-ends` with its public half. Enrolling needs
//!   the person credential (APR-AREQ6), which only this machine's daemon
//!   gives a command-line client, and the daemon asks the operating system to
//!   confirm the person.
//! - `ah approvals front-ends list` (`GET /api/v1/approval-front-ends`)
//! - `ah approvals front-ends revoke <NAME>`
//!   (`DELETE /api/v1/approval-front-ends/{name}`, the same confirmation),
//!   then remove the key from this machine.
//! - `ah approvals decide <ID> --front-end <NAME> (--approve | --reject)`:
//!   ask for a decision challenge, check that the bytes to sign bind this
//!   request and this decision, have the platform sign them after its own
//!   confirmation, and send the decision with the signature.

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use clap::{Args, Subcommand};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalFrontEnd, ApprovalFrontEndList, ApprovalRequest,
    ApprovalVerdict, DecisionChallenge, EnrolApprovalFrontEnd,
};
use ah_rest_server::handlers::approval_front_ends::{
    CHALLENGE_HEADER, FRONT_END_HEADER, SIGNATURE_HEADER, decision_digest, signed_message,
};

use crate::data_access_cmd::DaemonUiClient;
use crate::rest_cli::{
    RestTarget, RestTargetArgs, encode_path_segment_path, print_json, write_stdout_line,
};

/// A platform's key store of decision keys, one per front-end name. The
/// private half never leaves it, and it signs only after the platform has
/// confirmed the person (Touch ID, Windows Hello, polkit).
pub trait DecisionKeys: Send + Sync {
    /// Create the decision key of front-end `name`; refused when one already
    /// exists. Answers its public half: a P-256 point, uncompressed SEC1,
    /// base64url.
    fn create(&self, name: &str) -> Result<String>;
    /// Sign `message` (ECDSA P-256 with SHA-256) with `name`'s key once the
    /// platform has confirmed the person, showing them `prompt`. Answers the
    /// signature, DER or the 64-byte `r || s`, base64url.
    fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<String>;
    /// Delete `name`'s key; nothing to delete is not an error.
    fn remove(&self, name: &str) -> Result<()>;
}

/// What a front-end sends with its decision: the `Ah-Front-End`,
/// `Ah-Decision-Challenge` and `Ah-Decision-Signature` headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionProof {
    pub front_end: String,
    pub challenge: String,
    pub signature: String,
}

/// What the person is shown of a request before they confirm a decision:
/// what it does, its category and its session (Note 1219).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestView {
    /// The step, in one line.
    pub step: String,
    /// Its category.
    pub category: String,
    /// The session that asked, when there is one.
    pub session_id: Option<String>,
}

/// The server's approval front-end routes. Its futures are not `Send`: the
/// daemon's person credential lives only while its control-socket stream,
/// which is not `Sync`, stays open.
#[async_trait(?Send)]
pub trait FrontEndApi {
    /// `POST /api/v1/approval-front-ends`.
    async fn enrol(&self, body: &EnrolApprovalFrontEnd) -> Result<ApprovalFrontEnd>;
    /// `GET /api/v1/approval-front-ends`.
    async fn list(&self) -> Result<ApprovalFrontEndList>;
    /// `DELETE /api/v1/approval-front-ends/{name}`.
    async fn revoke(&self, name: &str) -> Result<()>;
    /// What request `request_id` asks for, in one line, to show the person.
    async fn request_summary(&self, request_id: &str) -> Result<RequestView>;
    /// `POST /api/v1/approval-requests/{id}/decision-challenge`.
    async fn challenge(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
    ) -> Result<DecisionChallenge>;
    /// `POST /api/v1/approval-requests/{id}/decision`, with the proof.
    async fn decide(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
        proof: &DecisionProof,
    ) -> Result<serde_json::Value>;
}

/// This platform's decision key store. On Linux it is the key-custody
/// broker's (APR-AREQ14), refused with a reason when the broker is not
/// running; elsewhere none is available in this build yet, and the refusal
/// names what is missing (APR-AREQ12).
pub fn platform_decision_keys() -> Result<Box<dyn DecisionKeys>> {
    #[cfg(target_os = "linux")]
    {
        platform_decision_keys_at(std::path::Path::new(
            ah_key_custody::linux::decision_client::DEFAULT_SOCKET,
        ))
    }
    #[cfg(target_os = "macos")]
    {
        let dir = ah_key_custody::macos::decision::MacDecisionKeys::default_dir()
            .context("HOME is not set, so there is no place for the decision keys")?;
        let keys = ah_key_custody::macos::decision::MacDecisionKeys::new(&dir)
            .with_context(|| format!("the decision key directory {}", dir.display()))?;
        Ok(Box::new(SecureEnclaveDecisionKeys(keys)))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let missing = if cfg!(windows) {
            "this build cannot hold a decision key yet: its Windows Hello key store is not \
             implemented (APR-AREQ12)"
        } else {
            "this platform has no decision key store (APR-AREQ12): no Secure Enclave, Windows \
             Hello or Linux decision helper"
        };
        Err(anyhow!(
            "{missing}; decide approval requests in Agent Harbor's own app or WebUI"
        ))
    }
}

/// The Secure Enclave keys of this user as [`DecisionKeys`] (macOS, APR-AREQ12
/// piece 2): the public half base64url, the signature DER base64url (the
/// server takes DER).
#[cfg(target_os = "macos")]
struct SecureEnclaveDecisionKeys(ah_key_custody::macos::decision::MacDecisionKeys);

#[cfg(target_os = "macos")]
impl DecisionKeys for SecureEnclaveDecisionKeys {
    fn create(&self, name: &str) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(self.0.create(name)?))
    }

    fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(self.0.sign(name, message, prompt)?))
    }

    fn remove(&self, name: &str) -> Result<()> {
        Ok(self.0.delete(name)?)
    }
}

/// The key-custody broker on `socket` as the decision key store (Linux,
/// APR-AREQ14).
#[cfg(target_os = "linux")]
pub fn broker_decision_keys(socket: &std::path::Path) -> Box<dyn DecisionKeys> {
    Box::new(BrokerDecisionKeys {
        client: ah_key_custody::linux::decision_client::DecisionClient::new(socket),
    })
}

/// [`platform_decision_keys`] with the broker's socket at `socket` (Linux).
#[cfg(target_os = "linux")]
pub fn platform_decision_keys_at(socket: &std::path::Path) -> Result<Box<dyn DecisionKeys>> {
    if !socket.exists() {
        bail!(
            "this host holds no decision keys: the Linux decision helper (the key-custody \
             broker at {}) is not running; a host whose NixOS configuration enables \
             services.agent-harbor.key-custody.approvalDecisions runs it (APR-AREQ15). Decide \
             approval requests in Agent Harbor's own app or WebUI",
            socket.display()
        );
    }
    Ok(broker_decision_keys(socket))
}

/// The broker's decision keys, as [`DecisionKeys`].
#[cfg(target_os = "linux")]
struct BrokerDecisionKeys {
    client: ah_key_custody::linux::decision_client::DecisionClient,
}

#[cfg(target_os = "linux")]
impl DecisionKeys for BrokerDecisionKeys {
    fn create(&self, name: &str) -> Result<String> {
        let public_key = self.client.create(name)?;
        Ok(URL_SAFE_NO_PAD.encode(public_key))
    }

    fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<String> {
        let signature = self.client.sign(name, message, prompt)?;
        Ok(URL_SAFE_NO_PAD.encode(signature))
    }

    fn remove(&self, name: &str) -> Result<()> {
        Ok(self.client.delete(name)?)
    }
}

/// Enrol front-end `name`: create its decision key, then send the key's
/// public half. A refused enrolment removes the key it created; a key this
/// machine already holds for `name` is left alone.
pub async fn enrol(
    keys: &dyn DecisionKeys,
    api: &dyn FrontEndApi,
    name: &str,
) -> Result<ApprovalFrontEnd> {
    let public_key = keys
        .create(name)
        .with_context(|| format!("creating the decision key of front-end {name}"))?;
    let body = EnrolApprovalFrontEnd {
        name: name.to_string(),
        public_key,
    };
    match api.enrol(&body).await {
        Ok(enrolled) => Ok(enrolled),
        Err(refusal) => {
            if let Err(error) = keys.remove(name) {
                return Err(refusal.context(format!(
                    "enrolling front-end {name} was refused, and its new decision key could \
                     not be removed from this machine: {error:#}"
                )));
            }
            Err(refusal.context(format!("enrolling front-end {name} was refused")))
        }
    }
}

/// Revoke front-end `name` on the server, then remove its key from this
/// machine. A refused revocation keeps the key.
pub async fn revoke(keys: &dyn DecisionKeys, api: &dyn FrontEndApi, name: &str) -> Result<()> {
    api.revoke(name).await.with_context(|| format!("revoking front-end {name}"))?;
    keys.remove(name).with_context(|| {
        format!("front-end {name} is revoked, but its decision key could not be removed")
    })
}

/// Decide request `request_id` as front-end `front_end`: the server's bytes
/// are signed only when they are the ones this request and this decision
/// call for, so a server cannot have the person sign something else.
pub async fn decide(
    keys: &dyn DecisionKeys,
    api: &dyn FrontEndApi,
    front_end: &str,
    request_id: &str,
    decision: &ApprovalDecisionRequest,
) -> Result<serde_json::Value> {
    let view = api.request_summary(request_id).await?;
    let challenge = api
        .challenge(request_id, decision)
        .await
        .with_context(|| format!("asking for a decision challenge for {request_id}"))?;
    let message = URL_SAFE_NO_PAD
        .decode(challenge.signed_message.trim_end_matches('='))
        .context("the server's bytes to sign are not base64url")?;
    let expected = signed_message(request_id, &challenge.challenge, &decision_digest(decision));
    if message != expected {
        bail!(
            "the server asked to sign bytes for another request or another decision than \
             {request_id}; nothing was signed"
        );
    }
    let verdict = match decision.decision {
        ApprovalVerdict::Approve if decision.edited_text.is_some() => "Approve, edited,",
        ApprovalVerdict::Approve => "Approve",
        ApprovalVerdict::Reject => "Reject",
    };
    // The prompt names what is decided, for which session, and as which
    // front-end: on a platform where another process of the person could ask
    // for a signature with its own wording (macOS, Note 1219), a spoof at
    // least reads differently from the real thing.
    let session = view
        .session_id
        .as_deref()
        .map(|session| format!(", session {session}"))
        .unwrap_or_default();
    let prompt = format!(
        "{verdict} approval request {request_id} for front-end {front_end}: {} ({}{session})",
        view.step, view.category
    );
    let signature = keys
        .sign(front_end, &message, &prompt)
        .with_context(|| format!("signing the decision as front-end {front_end}"))?;
    let proof = DecisionProof {
        front_end: front_end.to_string(),
        challenge: challenge.challenge,
        signature,
    };
    api.decide(request_id, decision, &proof)
        .await
        .with_context(|| format!("deciding approval request {request_id}"))
}

/// The front-ends as a table: name, state, who enrolled it, when, last use.
pub fn render_front_ends(list: &ApprovalFrontEndList) -> Vec<String> {
    if list.front_ends.is_empty() {
        return vec!["No approval front-ends.".to_string()];
    }
    let mut out = vec![format!(
        "{:<24} {:<8} {:<20} {:<26} {}",
        "NAME", "STATE", "ENROLLED BY", "ENROLLED", "LAST USED"
    )];
    for front_end in &list.front_ends {
        let state = if front_end.revoked_at.is_some() {
            "revoked"
        } else {
            "active"
        };
        out.push(format!(
            "{:<24} {:<8} {:<20} {:<26} {}",
            front_end.name,
            state,
            front_end.enrolled_by,
            front_end.enrolled_at,
            front_end.last_used_at.as_deref().unwrap_or("-")
        ));
    }
    out
}

/// `ah approvals`.
#[derive(Debug, Clone, Args)]
pub struct ApprovalsArgs {
    #[command(subcommand)]
    pub command: ApprovalsCommands,
}

/// The subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum ApprovalsCommands {
    /// Enrol, list and revoke the front-ends that decide approval requests
    /// themselves (APR-AREQ12)
    FrontEnds {
        #[command(subcommand)]
        command: FrontEndCommands,
    },
    /// Decide an approval request as an enrolled front-end: the platform
    /// confirms you (Touch ID, Windows Hello, polkit) and signs the decision
    Decide(DecideArgs),
}

/// `ah approvals front-ends`.
#[derive(Debug, Clone, Subcommand)]
pub enum FrontEndCommands {
    /// Create this machine's decision key for front-end NAME and enrol it.
    /// Talks to this machine's daemon, which asks the operating system to
    /// confirm you (APR-AREQ6)
    Enrol(FrontEndNameArgs),
    /// List the organization's front-ends, revoked ones included
    List(FrontEndListArgs),
    /// Revoke front-end NAME and remove its decision key from this machine.
    /// Talks to this machine's daemon, which asks the operating system to
    /// confirm you (APR-AREQ6)
    Revoke(FrontEndNameArgs),
}

/// `ah approvals front-ends enrol|revoke`.
#[derive(Debug, Clone, Args)]
pub struct FrontEndNameArgs {
    /// The front-end's name: 1 to 64 ASCII letters, digits, `-`, `_` or `.`
    pub name: String,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// `ah approvals front-ends list`.
#[derive(Debug, Clone, Args)]
pub struct FrontEndListArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// `ah approvals decide`.
#[derive(Debug, Clone, Args)]
#[command(group(clap::ArgGroup::new("verdict").required(true).args(["approve", "reject"])))]
pub struct DecideArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,
    /// The approval request's id
    pub id: String,
    /// The enrolled front-end whose decision key signs
    #[arg(long)]
    pub front_end: String,
    /// Approve the request
    #[arg(long)]
    pub approve: bool,
    /// Reject the request (needs --reason)
    #[arg(long, requires = "reason")]
    pub reject: bool,
    /// Send this text instead of the agent's (an edit-and-approve)
    #[arg(long, conflicts_with = "reject")]
    pub edited_text: Option<String>,
    /// Why
    #[arg(long)]
    pub reason: Option<String>,
    /// Print the server's JSON
    #[arg(long)]
    pub json: bool,
}

/// A path segment, with `/` encoded too.
fn segment(value: &str) -> String {
    encode_path_segment_path(value).replace('/', "%2F")
}

/// The `detail` of a problem document, or the status.
fn refusal(status: reqwest::StatusCode, body: &serde_json::Value) -> anyhow::Error {
    let detail = body
        .get("detail")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("the daemon answered {status}"));
    anyhow!("{status}: {detail}")
}

/// The server's routes, through the REST client (listing and deciding) and
/// through this machine's daemon with the person credential (enrolling and
/// revoking).
struct ServerApi {
    rest: Option<RestTarget>,
    daemon: Option<DaemonUiClient>,
}

impl ServerApi {
    fn rest(&self) -> Result<&RestTarget> {
        self.rest.as_ref().context("this command has no REST client")
    }

    fn daemon(&self) -> Result<&DaemonUiClient> {
        self.daemon.as_ref().context("this command has no connection to the daemon")
    }
}

#[async_trait(?Send)]
impl FrontEndApi for ServerApi {
    async fn enrol(&self, body: &EnrolApprovalFrontEnd) -> Result<ApprovalFrontEnd> {
        let body = serde_json::to_value(body).context("encode the enrolment")?;
        let (status, answer) = self
            .daemon()?
            .request(
                reqwest::Method::POST,
                "/api/v1/approval-front-ends",
                Some(&body),
            )
            .await?;
        if !status.is_success() {
            return Err(refusal(status, &answer));
        }
        serde_json::from_value(answer).context("decoding the enrolled front-end")
    }

    async fn list(&self) -> Result<ApprovalFrontEndList> {
        self.rest()?
            .get_json("/api/v1/approval-front-ends")
            .await
            .context("failed to list approval front-ends")
    }

    async fn revoke(&self, name: &str) -> Result<()> {
        let path = format!("/api/v1/approval-front-ends/{}", segment(name));
        let (status, answer) = self.daemon()?.request(reqwest::Method::DELETE, &path, None).await?;
        if !status.is_success() {
            return Err(refusal(status, &answer));
        }
        Ok(())
    }

    async fn request_summary(&self, request_id: &str) -> Result<RequestView> {
        let path = format!("/api/v1/approval-requests/{}", segment(request_id));
        let request: ApprovalRequest = self
            .rest()?
            .get_json(&path)
            .await
            .with_context(|| format!("reading approval request {request_id}"))?;
        Ok(RequestView {
            step: request.step.summary,
            category: request.category,
            session_id: request.session_id,
        })
    }

    async fn challenge(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
    ) -> Result<DecisionChallenge> {
        let path = format!(
            "/api/v1/approval-requests/{}/decision-challenge",
            segment(request_id)
        );
        self.rest()?.post_json(&path, decision).await
    }

    async fn decide(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
        proof: &DecisionProof,
    ) -> Result<serde_json::Value> {
        let path = format!("/api/v1/approval-requests/{}/decision", segment(request_id));
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (FRONT_END_HEADER, &proof.front_end),
            (CHALLENGE_HEADER, &proof.challenge),
            (SIGNATURE_HEADER, &proof.signature),
        ] {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_str(value).with_context(|| format!("the {name} header"))?,
            );
        }
        self.rest()?.post_json_with_headers(&path, decision, headers).await
    }
}

impl ApprovalsArgs {
    /// Run the command.
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        match self.command {
            ApprovalsCommands::FrontEnds {
                command: FrontEndCommands::Enrol(args),
            } => {
                let keys = platform_decision_keys()?;
                let api = ServerApi {
                    rest: None,
                    daemon: Some(DaemonUiClient::connect().await?),
                };
                let enrolled = enrol(keys.as_ref(), &api, &args.name).await?;
                if args.json {
                    return print_json(&enrolled);
                }
                write_stdout_line(format!(
                    "Enrolled approval front-end {}: its decisions are {}'s.",
                    enrolled.name, enrolled.enrolled_by
                ))
            }
            ApprovalsCommands::FrontEnds {
                command: FrontEndCommands::List(args),
            } => {
                let api = ServerApi {
                    rest: Some(args.target.client_or_local_daemon(config)?),
                    daemon: None,
                };
                let list = api.list().await?;
                if args.json {
                    return print_json(&list);
                }
                for line in render_front_ends(&list) {
                    write_stdout_line(line)?;
                }
                Ok(())
            }
            ApprovalsCommands::FrontEnds {
                command: FrontEndCommands::Revoke(args),
            } => {
                let keys = platform_decision_keys()?;
                let api = ServerApi {
                    rest: None,
                    daemon: Some(DaemonUiClient::connect().await?),
                };
                revoke(keys.as_ref(), &api, &args.name).await?;
                if args.json {
                    return print_json(&serde_json::json!({ "revoked": args.name }));
                }
                write_stdout_line(format!(
                    "Revoked approval front-end {}; its decisions are refused from now on.",
                    args.name
                ))
            }
            ApprovalsCommands::Decide(args) => {
                let keys = platform_decision_keys()?;
                let api = ServerApi {
                    rest: Some(args.target.client_or_local_daemon(config)?),
                    daemon: None,
                };
                let decision = ApprovalDecisionRequest {
                    decision: if args.reject {
                        ApprovalVerdict::Reject
                    } else {
                        ApprovalVerdict::Approve
                    },
                    edited_text: args.edited_text,
                    reason: args.reason,
                };
                let answer =
                    decide(keys.as_ref(), &api, &args.front_end, &args.id, &decision).await?;
                if args.json {
                    return print_json(&answer);
                }
                let status =
                    answer.get("status").and_then(serde_json::Value::as_str).unwrap_or("decided");
                write_stdout_line(format!(
                    "Approval request {} is {status}, decided as front-end {}.",
                    args.id, args.front_end
                ))
            }
        }
    }
}
