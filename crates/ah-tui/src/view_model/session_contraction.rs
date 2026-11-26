// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session's contraction record, as the TUI shows it
//! (`specs/Named-Starting-Points.md` § "A contracted session (NSP4)" and
//! § "Eligibility at admission (NSP5)"; `specs/TUI-PRD.md` § "Session
//! contraction record").
//!
//! A session started from a named starting point keeps a **remaining
//! selection** of the starting point's closure; the repositories it removes,
//! what happens to the cache artifacts derived from them, and why, are
//! recorded in the session's admitted execution contract
//! (`ExecutionContract.contraction`). The view reads that record from
//! `GET /api/v1/sessions/{id}/execution-contract` through the
//! [`SessionExecutionContractApi`] seam (a real
//! [`ah_rest_client::RestClient`] in production, a fake in tests) and turns
//! it into display lines with [`contraction_lines`], a pure function the
//! ratatui widget (`crate::view::session_contraction_view`) and end-to-end
//! tests share.
//!
//! The text itself is the contract type's canonical
//! [`ContractContraction::display_lines`], which the CLI prints too, so every
//! surface says the same words.

use ah_rest_api_contract::{ContractContraction, ExecutionContractRecord};
use async_trait::async_trait;
use reqwest::StatusCode;

/// The line [`contraction_lines`] gives instead of the removal lines when
/// the session keeps the full selection (an empty contraction record).
pub const FULL_SELECTION_LINE: &str = "full selection: nothing removed";

/// The reason [`contraction_lines`] gives a removed repository when the
/// record carries neither a per-repository reason nor an overall one.
/// Sealing requires a reason whenever something is removed, so this marks a
/// malformed record; it is shown rather than guessed at.
pub const NO_REASON_RECORDED: &str = "no reason recorded";

/// Async seam the contraction view reads the admitted contract through.
///
/// `Ok(None)` means the server has no admitted contract for the session
/// (`404`): a session admitted before execution contracts, or one whose
/// admission was not persisted. Every other failure is an `Err` with the
/// error in words.
#[async_trait]
pub trait SessionExecutionContractApi: Send + Sync {
    /// `GET /api/v1/sessions/{id}/execution-contract`.
    async fn get_session_execution_contract(
        &self,
        session_id: &str,
    ) -> Result<Option<ExecutionContractRecord>, String>;
}

#[async_trait]
impl SessionExecutionContractApi for ah_rest_client::RestClient {
    async fn get_session_execution_contract(
        &self,
        session_id: &str,
    ) -> Result<Option<ExecutionContractRecord>, String> {
        match ah_rest_client::RestClient::get_session_execution_contract(self, session_id).await {
            Ok(record) => Ok(Some(record)),
            Err(ah_rest_client::RestClientError::ServerError { status, .. })
                if status == StatusCode::NOT_FOUND =>
            {
                Ok(None)
            }
            Err(error) => Err(error.to_string()),
        }
    }
}

/// What the view knows about the session's contraction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionContractionState {
    /// Nothing asked yet.
    #[default]
    NotLoaded,
    /// The read is in flight.
    Loading,
    /// The server has no admitted contract for the session.
    NoContract,
    /// The contract carries no contraction: the session does not start from
    /// a named starting point.
    NotFromStartingPoint,
    /// The session's contraction record (possibly the empty record of the
    /// full selection).
    Loaded(Box<ContractContraction>),
    /// The read failed; the error in words.
    Error(String),
}

/// The contraction view's state for one session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionContractionViewModel {
    /// The session whose admitted contract is read.
    pub session_id: String,
    /// What is known about its contraction.
    pub state: SessionContractionState,
}

impl SessionContractionViewModel {
    /// A view model for `session_id`, nothing asked yet.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            state: SessionContractionState::NotLoaded,
        }
    }

    /// Take the contraction from an admitted contract record.
    pub fn apply_record(&mut self, record: Option<ExecutionContractRecord>) {
        self.state = match record {
            None => SessionContractionState::NoContract,
            Some(record) => match record.contract.contraction {
                Some(contraction) => SessionContractionState::Loaded(contraction),
                None => SessionContractionState::NotFromStartingPoint,
            },
        };
    }

    /// Read the session's admitted contract through `api` and keep its
    /// contraction. A failed read is kept as [`SessionContractionState::Error`]
    /// and also returned, so the caller can log it.
    pub async fn load(&mut self, api: &dyn SessionExecutionContractApi) -> Result<(), String> {
        self.state = SessionContractionState::Loading;
        match api.get_session_execution_contract(&self.session_id).await {
            Ok(record) => {
                self.apply_record(record);
                Ok(())
            }
            Err(error) => {
                let message = format!("Failed to read the session's execution contract: {error}");
                self.state = SessionContractionState::Error(message.clone());
                Err(message)
            }
        }
    }

    /// The lines the contraction view draws for the current state.
    pub fn lines(&self) -> Vec<String> {
        match &self.state {
            SessionContractionState::NotLoaded => vec!["Contraction not read yet".to_string()],
            SessionContractionState::Loading => vec!["Reading the execution contract…".to_string()],
            SessionContractionState::NoContract => {
                vec!["No admitted execution contract for this session".to_string()]
            }
            SessionContractionState::NotFromStartingPoint => {
                vec!["The session does not start from a named starting point".to_string()]
            }
            SessionContractionState::Loaded(contraction) => contraction_lines(contraction),
            SessionContractionState::Error(message) => vec![message.clone()],
        }
    }
}

/// Render a contraction record as display lines: exactly
/// [`ContractContraction::display_lines`], the canonical text the CLI, the
/// TUI and the WebUI share, so the three agree word for word:
///
/// ```text
/// starting point <name> (<mode> cache, artifact <identity>)
/// removed <repository>: <why removed>      (one per removed repository)
/// full selection: nothing removed          (instead, when nothing is removed)
/// remaining <repository>, <repository>
/// removed artifacts <identity>, ...        (composable, when any)
/// rebuilt artifacts <identity>, ...        (whole-workspace, when any)
/// reason: <reason>                         (when the record has one)
/// ```
///
/// A removed repository's reason is admission's `removalReasons[repo]`,
/// else the record's `reason`, else [`NO_REASON_RECORDED`].
pub fn contraction_lines(contraction: &ContractContraction) -> Vec<String> {
    contraction.display_lines()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A contraction admission offered (NSP5): two repositories removed, each
    /// with its own reason, on a composable backend.
    pub(crate) fn offered_contraction() -> ContractContraction {
        ContractContraction {
            starting_point: "sp-agent-harbor".to_string(),
            artifact: "sha256:publication".to_string(),
            cache_mode: "composable".to_string(),
            remaining_repositories: vec!["agent-harbor".to_string(), "docs".to_string()],
            removed_repositories: vec!["infra".to_string(), "platform".to_string()],
            removed_artifacts: vec![
                "sha256:infra-art".to_string(),
                "sha256:platform-art".to_string(),
            ],
            rebuilt_artifacts: vec![],
            reason: Some("admission offered the largest admissible selection".to_string()),
            removal_reasons: BTreeMap::from([
                (
                    "infra".to_string(),
                    "provider openai not allowed on infra".to_string(),
                ),
                (
                    "platform".to_string(),
                    "classified private: hosted agents excluded".to_string(),
                ),
            ]),
            focus: None,
        }
    }

    #[test]
    fn lines_list_each_removed_repository_with_its_own_reason() {
        let lines = contraction_lines(&offered_contraction());
        assert_eq!(
            lines[0],
            "starting point sp-agent-harbor (composable cache, artifact sha256:publication)"
        );
        assert!(
            lines.contains(&"removed infra: provider openai not allowed on infra".to_string()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(
                &"removed platform: classified private: hosted agents excluded".to_string()
            ),
            "{lines:#?}"
        );
        assert!(
            lines.contains(&"remaining agent-harbor, docs".to_string()),
            "{lines:#?}"
        );
        assert!(
            !lines.contains(&FULL_SELECTION_LINE.to_string()),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_removed_repository_without_its_own_reason_falls_back_to_the_record_reason() {
        let mut contraction = offered_contraction();
        contraction.removal_reasons.clear();
        contraction.reason = Some("the caller chose a smaller selection".to_string());
        let lines = contraction_lines(&contraction);
        assert!(
            lines.contains(&"removed infra: the caller chose a smaller selection".to_string()),
            "{lines:#?}"
        );
        contraction.reason = None;
        let lines = contraction_lines(&contraction);
        assert!(
            lines.contains(&format!("removed infra: {NO_REASON_RECORDED}")),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_full_selection_says_nothing_was_removed() {
        let contraction = ContractContraction {
            starting_point: "sp".to_string(),
            artifact: "sha256:a".to_string(),
            cache_mode: "whole-workspace".to_string(),
            remaining_repositories: vec!["agent-harbor".to_string()],
            removed_repositories: vec![],
            removed_artifacts: vec![],
            rebuilt_artifacts: vec![],
            reason: None,
            removal_reasons: BTreeMap::new(),
            focus: None,
        };
        let lines = contraction_lines(&contraction);
        assert!(
            lines.contains(&FULL_SELECTION_LINE.to_string()),
            "{lines:#?}"
        );
        assert!(
            !lines.iter().any(|l| l.starts_with("removed")),
            "{lines:#?}"
        );
    }

    struct FakeApi(Result<Option<ExecutionContractRecord>, String>);

    #[async_trait]
    impl SessionExecutionContractApi for FakeApi {
        async fn get_session_execution_contract(
            &self,
            _session_id: &str,
        ) -> Result<Option<ExecutionContractRecord>, String> {
            self.0.clone()
        }
    }

    #[tokio::test]
    async fn load_keeps_no_contract_and_errors_in_words() {
        let mut vm = SessionContractionViewModel::new("s-1");
        vm.load(&FakeApi(Ok(None))).await.expect("a 404 is not an error");
        assert_eq!(vm.state, SessionContractionState::NoContract);

        let error = vm.load(&FakeApi(Err("HTTP 500".to_string()))).await.expect_err("500");
        assert!(error.contains("HTTP 500"), "{error}");
        assert_eq!(vm.lines(), vec![error]);
    }
}
