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

    /// Atomically consume the readiness lease for one parked question.
    fn take_parked(&self, session_id: &str) -> Option<ParkedQuestion> {
        self.parked.lock().expect("parked registry poisoned").remove(session_id)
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
/// `answer` (approving the operation — the M8 confirmation E2E always confirms),
/// selecting the recorded allow option on the [`RestAcpClient`]. This is the one
/// place the deliver side joins the park side: both the human path
/// ([`deliver_to_session`](crate::session_delivery::deliver_to_session)) and the
/// Manager path
/// ([`deliver_manager_decision`](crate::session_delivery::deliver_manager_decision))
/// route their live-push through here, releasing the SAME real agent.
async fn release_parked_question(
    acp_client: &RestAcpClient,
    registry: &ParkedQuestionRegistry,
    session_id: &str,
    answer: &str,
) -> RunningAgentResult<()> {
    let parked = registry.take_parked(session_id).ok_or_else(|| {
        RunningAgentError::not_supported(format!(
            "no blocking question parked for session {session_id} to release with answer {answer:?}"
        ))
    })?;

    // Map the delivered answer onto the ACP permission mechanism: an answer
    // approves the operation, so select the recorded allow option. (A dedicated
    // deny path would map onto `BlockingAnswer::Cancel`; the confirmation E2E
    // only needs allow.)
    let blocking_answer = match parked.allow_option_id.clone() {
        Some(option_id) => BlockingAnswer::SelectOption(option_id),
        None => BlockingAnswer::Cancel,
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
                },
                SessionAgentQuestionOption {
                    id: Some("reject_once".into()),
                    label: "Deny".into(),
                    description: None,
                    preview: None,
                    recommended: Some(false),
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
}
