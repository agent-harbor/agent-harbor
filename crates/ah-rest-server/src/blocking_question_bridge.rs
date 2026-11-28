// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M8** — the connected pipe that releases a real
//! agent parked on a synchronous blocking question.
//!
//! M4 built the two halves of the park/release seam but never joined them in
//! production:
//!
//! - the **park** side: [`RestAcpClient::request_permission`] parks a live agent
//!   on a blocking `agentQuestion` (emitting `SessionAwaitingInput` +
//!   `SessionEvent::AgentQuestion`) and *holds* the ACP `request_permission` RPC
//!   until an answer is delivered through
//!   [`RestAcpClient::answer_question`](crate::acp_client::RestAcpClient::answer_question);
//! - the **deliver** side: [`Session::deliver`](ah_running_agent::Session::deliver)
//!   pushes an answer into a live session (or resumes a dormant one), emitting
//!   `SessionResumed{deliverer}`.
//!
//! But nothing wired the deliver side's live-push to the park side's release: a
//! `Session::deliver` on a question-parked live session called a generic live
//! transport that did **not** resolve the held `request_permission` RPC, so the
//! real agent stayed blocked forever. The
//! answer (whether the Manager's or the human's) never reached the agent.
//!
//! This module is that missing bridge. The [`BlockingQuestionAgent`] is a
//! [`RunningAgent`] whose `send_input(Prompt(answer))` calls
//! `RestAcpClient::answer_question(request_id, …)` — resolving the held RPC so
//! the same real agent continues. Because it is the *live handle* a
//! question-parked `Session` carries, the unified `Session::deliver` seam routes
//! the Manager's or the human's answer straight through it, unchanged. The
//! [`ParkedQuestionRegistry`] is the [`BlockingQuestionPark`] the ACP client
//! parks into; it remembers the `request_id` each session parked under and which
//! ACP option means "allow", so the bridge can map a delivered free-text answer
//! onto the concrete permission option the real agent presented.
//!
//! See `specs/Agent-Question-Automation.md` §"Layer 5" and
//! `Agent-Question-Automation.milestones.org` M8.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_running_agent::{
    AgentCapabilities, AgentInput, RunningAgent, RunningAgentError, RunningAgentResult,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::acp_client::{BlockingAnswer, BlockingQuestion, BlockingQuestionPark, RestAcpClient};
use crate::dependencies::TaskController;
use ah_rest_api_contract::{PermissionOptionKind, SessionAgentQuestionOption};

/// What a session parked on: the `request_id` correlating the held ACP RPC and
/// the option to select when the delivered answer approves the operation.
#[derive(Debug, Clone)]
pub struct ParkedQuestion {
    /// The session id that parked (the real ACP session id the live agent minted).
    pub session_id: String,
    /// The `request_id` minted by [`RestAcpClient::request_permission`] and
    /// carried on the `SessionAwaitingInput` / `SessionEvent::AgentQuestion`
    /// park events. This is the key [`RestAcpClient::answer_question`] releases
    /// on.
    pub request_id: String,
    /// The ACP option id that means "allow / proceed" (the recommended option,
    /// falling back to the first). Selecting it releases the real agent to
    /// continue.
    pub allow_option_id: Option<String>,
    /// The blocking question itself, for diagnostics / assertions.
    pub question: BlockingQuestion,
}

/// The [`BlockingQuestionPark`] the [`RestAcpClient`] parks into. Records the
/// `request_id` (and the allow option) each session parked under, so a later
/// [`Session::deliver`](ah_running_agent::Session::deliver) can resolve the held
/// RPC through [`BlockingQuestionAgent`].
///
/// This is the daemon-supplied park implementation the ACP client's
/// [`RestAcpClient::set_question_park`] seam expects (Agent-Question-Automation
/// M4 left it unimplemented in the OSS tree).
#[derive(Clone, Default)]
pub struct ParkedQuestionRegistry {
    parked: Arc<Mutex<HashMap<String, ParkedQuestion>>>,
}

impl ParkedQuestionRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// The question a session is currently parked on, if any.
    pub fn parked_for(&self, session_id: &str) -> Option<ParkedQuestion> {
        self.parked.lock().expect("parked registry poisoned").get(session_id).cloned()
    }

    /// Atomically consume the readiness lease for the question `session_id`
    /// is parked on, when it is still `request_id`'s.
    fn take_parked_request(&self, session_id: &str, request_id: &str) -> Option<ParkedQuestion> {
        let mut parked = self.parked.lock().expect("parked registry poisoned");
        if parked.get(session_id)?.request_id != request_id {
            return None;
        }
        parked.remove(session_id)
    }

    /// `true` if any session is currently parked.
    pub fn is_empty(&self) -> bool {
        self.parked.lock().expect("parked registry poisoned").is_empty()
    }

    /// Wait (polling) until `session_id` parks, up to `timeout`. Returns the
    /// parked question, or `None` if the timeout elapsed. This is how a caller
    /// synchronizes an answer delivery with the real agent actually reaching the
    /// `request_permission` park point.
    pub async fn wait_for_park(
        &self,
        session_id: &str,
        timeout: std::time::Duration,
    ) -> Option<ParkedQuestion> {
        let started = std::time::Instant::now();
        loop {
            if let Some(parked) = self.parked_for(session_id) {
                return Some(parked);
            }
            if started.elapsed() >= timeout {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Wait (polling) until *any* session parks, up to `timeout`. Returns the
    /// first parked question. Used when the session id is minted by the live
    /// agent (so the caller learns it only once the agent reaches the park
    /// point) — the M8 E2E drives a single session, so the first park is the one.
    pub async fn wait_for_park_any(&self, timeout: std::time::Duration) -> Option<ParkedQuestion> {
        let started = std::time::Instant::now();
        loop {
            if let Some(parked) =
                self.parked.lock().expect("parked registry poisoned").values().next().cloned()
            {
                return Some(parked);
            }
            if started.elapsed() >= timeout {
                return None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}

/// Resolve the held ACP `request_permission` RPC for `session_id` by delivering
/// `answer`, mapped onto one of the options the agent offered
/// ([`answer_selection`]). This is the one place the deliver side joins the park
/// side: both the human path
/// ([`deliver_to_session`](crate::session_delivery::deliver_to_session)) and the
/// Manager path
/// ([`deliver_manager_decision`](crate::session_delivery::deliver_manager_decision))
/// route their live-push through here, releasing the SAME real agent.
///
/// An answer that cannot be read as a choice of the permission gate's options
/// releases nothing: the question stays parked for the operator and the
/// delivery fails.
async fn release_parked_question(
    acp_client: &RestAcpClient,
    registry: &ParkedQuestionRegistry,
    session_id: &str,
    answer: &str,
) -> RunningAgentResult<()> {
    let parked = registry.parked_for(session_id).ok_or_else(|| {
        RunningAgentError::not_supported(format!(
            "no blocking question parked for session {session_id} to release with answer {answer:?}"
        ))
    })?;
    // The Manager's answer arrives framed for the agent (`[from: Manager]`,
    // perhaps after the multi-participant preamble); the gate is released on
    // what the answerer said, not on the framing.
    let said = ah_rest_api_contract::attributed_message_body(answer);
    let blocking_answer = answer_selection(&parked, said).ok_or_else(|| {
        RunningAgentError::not_supported(format!(
            "the answer {answer:?} neither names an option of permission gate {} nor approves or refuses it",
            parked.request_id
        ))
    })?;
    // Consume the park only once the answer is known to release it, so an
    // unreadable answer leaves it for the operator. A delivery racing this one
    // finds it gone.
    let Some(parked) = registry.take_parked_request(session_id, &parked.request_id) else {
        return Err(RunningAgentError::not_supported(format!(
            "blocking question {} for session {session_id} was released by another delivery",
            parked.request_id
        )));
    };

    let released = acp_client.answer_question(&parked.request_id, blocking_answer).await;
    if !released {
        return Err(RunningAgentError::not_supported(format!(
            "blocking question {} for session {session_id} had no waiting request_permission RPC to release",
            parked.request_id
        )));
    }
    Ok(())
}

/// The first words that refuse a permission gate, compared case-insensitively
/// with the answer's first word(s) (`specs/Agent-Question-Automation.md`
/// § "Answering a permission gate", rule 2).
const REFUSALS: &[&str] = &[
    "no", "deny", "reject", "don't", "dont", "do not", "never", "stop", "cancel",
];

/// The first words that approve a permission gate (rule 3).
const APPROVALS: &[&str] = &[
    "yes", "allow", "approve", "proceed", "ok", "okay", "go", "sure", "confirm",
];

/// Map a delivered `answer` onto the option of `parked` it chooses
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate"):
///
/// 1. an answer naming an offered option by id or label selects it;
/// 2. a refusal denies the gate: `reject_once`, else another reject option,
///    else the request is cancelled;
/// 3. an approval allows it once: `allow_once`, never `allow_always` unless
///    named (a gate offering no `allow_once` is not approved by it);
/// 4. anything else chooses nothing (`None`).
///
/// A question that is not a permission gate (its options carry no permission
/// kind) keeps the rule it has always had after rule 1: its recommended
/// option, else its first.
pub fn answer_selection(parked: &ParkedQuestion, answer: &str) -> Option<BlockingAnswer> {
    let options = &parked.question.options;
    let wanted = answer.trim();
    if wanted.is_empty() {
        return None;
    }
    if let Some(id) = named_option(options, wanted).and_then(option_id) {
        return Some(BlockingAnswer::SelectOption(id));
    }
    if !SessionAgentQuestionOption::is_permission_gate(options) {
        return parked.allow_option_id.clone().map(BlockingAnswer::SelectOption);
    }
    match first_word_verdict(wanted)? {
        false => Some(
            verdict_option(options, false)
                .and_then(option_id)
                .map_or(BlockingAnswer::Cancel, BlockingAnswer::SelectOption),
        ),
        true => verdict_option(options, true)
            .and_then(option_id)
            .map(BlockingAnswer::SelectOption),
    }
}

/// The option of a permission gate `options` that `answer` chooses, by the
/// rules of [`answer_selection`], for a gate whose options have no ids: a
/// native TUI tool-approval dialog the recorder recognized, answered by
/// driving its label. `None` when the answer chooses no option (rule 4), and
/// when it refuses a gate that offers no reject option: a dialog cannot be
/// cancelled the way an RPC can, so the operator decides it.
pub fn gate_option_for<'a>(
    options: &'a [SessionAgentQuestionOption],
    answer: &str,
) -> Option<&'a SessionAgentQuestionOption> {
    let wanted = answer.trim();
    if wanted.is_empty() {
        return None;
    }
    named_option(options, wanted).or_else(|| verdict_option(options, first_word_verdict(wanted)?))
}

/// Rule 1: the option `wanted` names by id or label, ignoring case and
/// surrounding whitespace.
fn named_option<'a>(
    options: &'a [SessionAgentQuestionOption],
    wanted: &str,
) -> Option<&'a SessionAgentQuestionOption> {
    options.iter().find(|option| {
        option.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(wanted))
            || option.label.trim().eq_ignore_ascii_case(wanted)
    })
}

/// Rules 2 and 3: the option a refusal (`approves == false`) or an approval
/// selects. A refusal takes `reject_once`, else `reject_always`; an approval
/// takes only `allow_once`, since `allow_always` grants more than this gate
/// and only naming it (rule 1) selects it.
fn verdict_option(
    options: &[SessionAgentQuestionOption],
    approves: bool,
) -> Option<&SessionAgentQuestionOption> {
    let with_kind =
        |kind: PermissionOptionKind| options.iter().find(|option| option.permission == Some(kind));
    if approves {
        with_kind(PermissionOptionKind::AllowOnce)
    } else {
        with_kind(PermissionOptionKind::RejectOnce)
            .or_else(|| with_kind(PermissionOptionKind::RejectAlways))
    }
}

/// Whether `answer` begins with a refusal (`Some(false)`) or an approval
/// (`Some(true)`); `None` when it begins with neither. A refusal is checked
/// first, so "no, go ahead" is not an approval.
fn first_word_verdict(answer: &str) -> Option<bool> {
    // A typographic apostrophe (`don’t`), which models often write, reads
    // as the plain one.
    let lowered = answer.to_lowercase().replace('\u{2019}', "'");
    let starts_with_word = |word: &str| {
        lowered.strip_prefix(word).is_some_and(|rest| {
            rest.chars().next().is_none_or(|next| !next.is_alphanumeric() && next != '\'')
        })
    };
    if REFUSALS.iter().any(|word| starts_with_word(word)) {
        Some(false)
    } else if APPROVALS.iter().any(|word| starts_with_word(word)) {
        Some(true)
    } else {
        None
    }
}

fn option_id(option: &SessionAgentQuestionOption) -> Option<String> {
    option.id.clone()
}

/// A [`TaskController`] whose structured-prompt delivery RELEASES the session's parked
/// blocking question (via [`RestAcpClient::answer_question`]) instead of pushing
/// a prompt to a running backend.
///
/// This is the production-faithful bridge for a question-parked live session:
/// both delivery paths build their live handle as a
/// [`LiveAgentBridge`](crate::session_delivery::LiveAgentBridge) over a
/// `TaskController` and route `send_input(Prompt)` -> `send_prompt`. Supplying
/// this controller makes that push resolve the held ACP RPC, so the Manager's or
/// the human's answer — delivered through the unchanged
/// [`deliver_manager_decision`](crate::session_delivery::deliver_manager_decision)
/// / [`deliver_to_session`](crate::session_delivery::deliver_to_session) seams —
/// reaches and unblocks the real agent.
pub struct BlockingQuestionReleaseController {
    acp_client: Arc<RestAcpClient>,
    registry: ParkedQuestionRegistry,
}

impl BlockingQuestionReleaseController {
    /// Build the release controller over the `acp_client` holding parked RPCs and
    /// the `registry` recording what each session parked on.
    pub fn new(acp_client: Arc<RestAcpClient>, registry: ParkedQuestionRegistry) -> Self {
        Self {
            acp_client,
            registry,
        }
    }
}

#[async_trait]
impl TaskController for BlockingQuestionReleaseController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        release_parked_question(&self.acp_client, &self.registry, session_id, message)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    async fn structured_prompt_ready(&self, session_id: &str) -> bool {
        self.registry.parked_for(session_id).is_some()
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        release_parked_question(&self.acp_client, &self.registry, session_id, message)
            .await
            .map_err(|error| match error {
                RunningAgentError::NotSupported(_) | RunningAgentError::NotRunning(_) => {
                    ah_core::structured_prompt::StructuredPromptDeliveryError::unavailable(
                        session_id,
                    )
                }
                error => {
                    ah_core::structured_prompt::StructuredPromptDeliveryError::DeliveryFailed {
                        session_id: session_id.to_string(),
                        detail: error.to_string(),
                    }
                }
            })
    }
}

/// Pick the ACP option that means "allow / proceed" from a parked question: the
/// first `recommended` option (the ACP client marks allow options recommended),
/// falling back to the first option.
fn allow_option_id(question: &BlockingQuestion) -> Option<String> {
    question
        .options
        .iter()
        .find(|o| o.recommended.unwrap_or(false))
        .or_else(|| question.options.first())
        .and_then(|o| o.id.clone())
}

impl BlockingQuestionPark for ParkedQuestionRegistry {
    fn park(&self, session_id: &str, request_id: &str, question: &BlockingQuestion) {
        let parked = ParkedQuestion {
            session_id: session_id.to_string(),
            request_id: request_id.to_string(),
            allow_option_id: allow_option_id(question),
            question: question.clone(),
        };
        self.parked
            .lock()
            .expect("parked registry poisoned")
            .insert(session_id.to_string(), parked);
    }
}

/// The live handle a question-parked [`Session`](ah_running_agent::Session)
/// carries so the unified [`Session::deliver`](ah_running_agent::Session::deliver)
/// seam releases the held ACP `request_permission` RPC.
///
/// `send_input(Prompt(answer))` resolves the parked question by calling
/// [`RestAcpClient::answer_question`], selecting the recorded allow option so the
/// real agent proceeds. This is the load-bearing wire the M8 E2E exercises: the
/// Manager's (or the human's) answer, delivered through `Session::deliver`,
/// actually reaches — and unblocks — the same real agent.
pub struct BlockingQuestionAgent {
    session_id: String,
    acp_client: Arc<RestAcpClient>,
    registry: ParkedQuestionRegistry,
    events_tx: broadcast::Sender<ah_core::task_manager::SessionEvent>,
}

impl BlockingQuestionAgent {
    /// Build the release bridge for `session_id` over the `acp_client` holding
    /// the parked RPC and the `registry` recording what it parked on.
    pub fn new(
        session_id: impl Into<String>,
        acp_client: Arc<RestAcpClient>,
        registry: ParkedQuestionRegistry,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(16);
        Self {
            session_id: session_id.into(),
            acp_client,
            registry,
            events_tx,
        }
    }

    /// Resolve the held `request_permission` RPC for this session by delivering
    /// `answer` (selecting the allow option). Returns an error if no question was
    /// parked or the release found no waiting RPC.
    async fn release(&self, answer: &str) -> RunningAgentResult<()> {
        release_parked_question(&self.acp_client, &self.registry, &self.session_id, answer).await
    }
}

#[async_trait]
impl RunningAgent for BlockingQuestionAgent {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            structured_prompt: true,
            ..AgentCapabilities::default()
        }
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        match input {
            AgentInput::Prompt(answer) => self.release(&answer).await,
            AgentInput::Keystrokes(_) => Err(RunningAgentError::not_supported(
                "send_input(Keystrokes) to a blocking-question release bridge",
            )),
            AgentInput::AcpRequest(_) => Err(RunningAgentError::not_supported(
                "send_input(AcpRequest) to a blocking-question release bridge",
            )),
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, _model_id: &str) -> RunningAgentResult<()> {
        Err(RunningAgentError::not_supported(
            "set_model on a blocking-question release bridge",
        ))
    }

    async fn respond_to_permission(&self, _req_id: &str, _allow: bool) -> RunningAgentResult<()> {
        Err(RunningAgentError::not_supported(
            "respond_to_permission on a blocking-question release bridge",
        ))
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        Ok(())
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        Ok(0)
    }

    async fn is_running(&self) -> bool {
        // The real agent is alive — it is blocked inside request_permission,
        // which is exactly the live-awaiting state `Session::deliver` routes a
        // push (→ release) to.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionAgentQuestionKind, SessionAgentQuestionOption};
    use ah_running_agent::{Session, SessionDeliverer, SessionInbox, SessionLiveness};

    fn confirmation_question() -> BlockingQuestion {
        BlockingQuestion {
            kind: SessionAgentQuestionKind::Confirmation,
            prompt: "Delete temp/scratch.tmp?".into(),
            options: vec![
                SessionAgentQuestionOption {
                    id: Some("allow_once".into()),
                    label: "Allow Once".into(),
                    description: None,
                    preview: None,
                    recommended: Some(true),
                    permission: None,
                },
                SessionAgentQuestionOption {
                    id: Some("reject_once".into()),
                    label: "Deny".into(),
                    description: None,
                    preview: None,
                    recommended: Some(false),
                    permission: None,
                },
            ],
        }
    }

    #[derive(Default)]
    struct NoopInbox;
    #[async_trait]
    impl SessionInbox for NoopInbox {
        async fn enqueue(
            &self,
            _session_id: &str,
            _message: &str,
        ) -> RunningAgentResult<Option<SessionLiveness>> {
            Ok(None)
        }
    }

    /// The registry records the allow option and correlates it by request id.
    #[test]
    #[serial_test::parallel(env)]
    fn registry_records_allow_option() {
        let registry = ParkedQuestionRegistry::new();
        registry.park("sess-1", "req-1", &confirmation_question());
        let parked = registry.parked_for("sess-1").expect("parked");
        assert_eq!(parked.request_id, "req-1");
        assert_eq!(parked.allow_option_id.as_deref(), Some("allow_once"));
    }

    /// Delivering an answer through `Session::deliver` on a question-parked live
    /// session routes to the bridge, which releases the held RPC by selecting the
    /// allow option. This is the connected pipe M8 wires end-to-end.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn deliver_releases_parked_question_via_answer_question() {
        // A real RestAcpClient in non-auto-approve mode holds the RPC.
        let acp = RestAcpClient::with_config(crate::acp_client::RestAcpClientConfig {
            auto_approve_permissions: false,
            ..Default::default()
        });
        let registry = ParkedQuestionRegistry::new();
        acp.set_question_park(Arc::new(registry.clone())).await;

        // Simulate the ACP client parking (as request_permission does): register
        // the release oneshot and record the park.
        let (tx, rx) = tokio::sync::oneshot::channel::<BlockingAnswer>();
        acp.insert_pending_question_for_test("req-42", tx).await;
        registry.park("sess-42", "req-42", &confirmation_question());

        // The bridge is the live handle the parked session carries.
        let bridge = Arc::new(BlockingQuestionAgent::new(
            "sess-42",
            acp.clone(),
            registry.clone(),
        ));
        let mut session = Session::live("sess-42", bridge);
        session.set_inbox(Arc::new(NoopInbox));
        session.set_awaiting_input(true);
        assert_eq!(session.liveness().await, SessionLiveness::Live);

        // Deliver the answer through the unified seam.
        session
            .deliver("Yes, delete it.", SessionDeliverer::Manager)
            .await
            .expect("deliver releases the parked question");

        // The held RPC received the allow selection.
        let released = rx.await.expect("the request_permission RPC was released");
        match released {
            BlockingAnswer::SelectOption(id) => assert_eq!(id, "allow_once"),
            other => panic!("expected allow selection, got {other:?}"),
        }
        // The pending question is consumed.
        assert!(!acp.has_pending_question("req-42").await);
        assert!(
            registry.is_empty(),
            "released question must revoke readiness"
        );
    }

    /// A permission gate as the ACP client parks one: each option carries
    /// the permission kind it was offered as.
    fn gate_question(kinds: &[(&str, &str, PermissionOptionKind)]) -> BlockingQuestion {
        BlockingQuestion {
            kind: SessionAgentQuestionKind::SingleChoice,
            prompt: "Permission requested for tool call rm-1".into(),
            options: kinds
                .iter()
                .map(|(id, label, kind)| SessionAgentQuestionOption {
                    id: Some((*id).into()),
                    label: (*label).into(),
                    recommended: Some(kind.allows()),
                    permission: Some(*kind),
                    ..Default::default()
                })
                .collect(),
        }
    }

    fn parked_on(question: BlockingQuestion) -> ParkedQuestion {
        let registry = ParkedQuestionRegistry::new();
        registry.park("sess", "req", &question);
        registry.parked_for("sess").expect("parked")
    }

    fn selected(id: &str) -> Option<String> {
        Some(id.to_string())
    }

    /// The answer's mapping onto a permission gate's options
    /// (`specs/Agent-Question-Automation.md` § "Answering a permission
    /// gate"): a named option is selected; a refusal denies (reject once,
    /// else cancel); an approval allows once and never always; anything else
    /// chooses nothing. A question that is not a gate keeps its recommended
    /// fallback.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_answer_selects_the_gate_option_it_says() {
        use PermissionOptionKind::{AllowAlways, AllowOnce, RejectAlways, RejectOnce};
        let full = parked_on(gate_question(&[
            ("allow_always", "Always Allow", AllowAlways),
            ("allow", "Allow", AllowOnce),
            ("reject", "Reject", RejectOnce),
        ]));
        let choice = |parked: &ParkedQuestion, answer: &str| match answer_selection(parked, answer)
        {
            Some(BlockingAnswer::SelectOption(id)) => Some(id),
            Some(BlockingAnswer::Cancel) => Some("<cancel>".into()),
            None => None,
        };
        for (answer, expected) in [
            ("No, do not delete it.", selected("reject")),
            ("  don't run that", selected("reject")),
            ("Don\u{2019}t delete it", selected("reject")),
            ("Deny.", selected("reject")),
            ("Yes, delete it.", selected("allow")),
            ("Proceed", selected("allow")),
            ("always allow", selected("allow_always")),
            ("reject", selected("reject")),
            ("No, go ahead", selected("reject")),
            ("Maybe later.", None),
            ("nobody would mind", None),
            ("", None),
        ] {
            assert_eq!(choice(&full, answer), expected, "answer {answer:?}");
        }

        // No reject option: a refusal cancels the request.
        let allow_only = parked_on(gate_question(&[("allow", "Allow", AllowOnce)]));
        assert_eq!(choice(&allow_only, "No"), Some("<cancel>".into()));
        // Only a persistent reject: it is the refusal's option.
        let reject_always = parked_on(gate_question(&[
            ("allow", "Allow", AllowOnce),
            ("never", "Never", RejectAlways),
        ]));
        assert_eq!(choice(&reject_always, "no"), selected("never"));
        // Only a persistent allow: an approval does not take it.
        let always_only = parked_on(gate_question(&[
            ("allow_always", "Always Allow", AllowAlways),
            ("reject", "Reject", RejectOnce),
        ]));
        assert_eq!(choice(&always_only, "Yes"), None);

        // Not a gate: a named option, else the recommended one.
        let plain = parked_on(confirmation_question());
        assert_eq!(choice(&plain, "Deny"), selected("reject_once"));
        assert_eq!(choice(&plain, "whatever"), selected("allow_once"));
    }

    /// A Manager "No" delivered to a session held on a permission gate
    /// releases the held RPC with the reject option, and an answer that is
    /// neither leaves the gate parked and its RPC held for the operator.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_no_denies_the_gate_and_an_unclear_answer_releases_nothing() {
        let acp = RestAcpClient::with_config(crate::acp_client::RestAcpClientConfig {
            auto_approve_permissions: false,
            ..Default::default()
        });
        let registry = ParkedQuestionRegistry::new();
        acp.set_question_park(Arc::new(registry.clone())).await;
        let (tx, mut rx) = tokio::sync::oneshot::channel::<BlockingAnswer>();
        acp.insert_pending_question_for_test("req-7", tx).await;
        registry.park(
            "sess-7",
            "req-7",
            &gate_question(&[
                ("allow", "Allow", PermissionOptionKind::AllowOnce),
                ("reject", "Reject", PermissionOptionKind::RejectOnce),
            ]),
        );
        let bridge = Arc::new(BlockingQuestionAgent::new(
            "sess-7",
            acp.clone(),
            registry.clone(),
        ));
        let mut session = Session::live("sess-7", bridge);
        session.set_inbox(Arc::new(NoopInbox));
        session.set_awaiting_input(true);

        // The Manager's delivery path: its answer reaches the bridge framed
        // with its `[from: Manager]` header (`ManagerDelivery::deliver_answer`).
        let manager =
            || ah_rest_api_contract::Participant::from_deliverer(SessionDeliverer::Manager);
        assert!(
            session.deliver_as("Let me think.", manager()).await.is_err(),
            "an unreadable answer is not delivered"
        );
        assert!(rx.try_recv().is_err(), "the RPC is still held");
        assert!(acp.has_pending_question("req-7").await);
        assert!(
            registry.parked_for("sess-7").is_some(),
            "the gate stays parked"
        );

        session
            .deliver_as("No, do not delete it.", manager())
            .await
            .expect("a refusal is delivered");
        match rx.await.expect("the RPC was released") {
            BlockingAnswer::SelectOption(id) => assert_eq!(id, "reject"),
            other => panic!("expected the reject option, got {other:?}"),
        }
        assert!(registry.is_empty());
    }
}
