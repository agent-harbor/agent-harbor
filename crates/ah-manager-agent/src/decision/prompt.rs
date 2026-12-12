// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt assembler (deliverable 1): load the shared Manager prefix + the
//! per-situation body from `ah-lib` and fill the injected `{{VARS}}`.
//!
//! # Cache-efficient layout
//!
//! Per `specs/Manager-Agent-Invocations.md` §"Prompt Templates as
//! Textual Functions" and `Long-Horizon-Task-Execution.md` §Start-Up Agent
//! Prompt, the assembled prompt puts **static instruction content first**
//! (identical across invocations of a situation → prompt-cache hits) and the
//! **injected, situation-specific context last** (only those tokens are charged
//! at full price). The assembler preserves that order:
//!
//! 1. the shared prefix (`ah-lib/agents/Manager-Agent.md`, static),
//! 2. the situation body (`ah-lib/agents/manager/<Situation>.md`, static
//!    instructions with the `{{VARS}}` living in a trailing "Injected Context"
//!    section), then
//! 3. variable substitution — which only rewrites the trailing placeholders,
//!    leaving the static prefix/body bytes untouched.
//!
//! The templates are authored prefix-stable (they do not interpolate variables
//! into the middle of the instruction body), so substituting the trailing
//! `{{VARS}}` does not disturb the cache-stable prefix.
//!
//! # Injected values are never scanned
//!
//! Many injected values are text the Manager does not control: a chat
//! message and its room history, an implementer's question and its recent
//! messages, the operator's answers. Substitution therefore makes one pass
//! over the **template** (`render_template`): each placeholder the template
//! holds is replaced by its value, and the value is copied into the prompt
//! verbatim, never scanned for placeholders in turn. A `{{NAME}}` written in
//! a chat message stays literal text: it cannot expand to an internal value
//! such as the instructions inbox or the journal directory, and an unknown one
//! cannot fail the assembly, which would leave the Manager unable to answer in
//! that room. The check for unfilled placeholders reads the template only
//! (#626).

use ah_lib_loader::{AhLib, AhLibError};

use crate::decision::boundary::ConsentBoundary;
use crate::decision::channel::{ChannelClassification, ChannelRouting, ChannelSharedContext};
use crate::decision::context::{DecisionContext, DecisionPoint, ImplementerState};
use crate::decision::situation::ManagerSituation;

/// The shared system-prompt prefix asset name (loaded via
/// [`AhLib::agent_prompt`]).
const SHARED_PREFIX_STEM: &str = "Manager-Agent";

/// Errors from prompt assembly.
#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    /// A template asset could not be loaded from `ah-lib`.
    #[error("failed to load ah-lib asset: {0}")]
    AhLib(#[from] AhLibError),
    /// The template holds a `{{VAR}}` placeholder the assembler has no value
    /// for. Only the template is checked: a placeholder token inside an
    /// injected value is literal text and never fails the assembly.
    #[error("prompt template has an unfilled placeholder: {0}")]
    UnfilledPlaceholder(String),
}

/// An assembled Manager prompt, split so callers/tests can inspect the
/// cache-stable prefix separately from the fully-substituted whole.
#[derive(Debug, Clone)]
pub struct AssembledPrompt {
    /// The cache-stable prefix: the shared prefix + the static situation body,
    /// **before** variable substitution. Byte-identical across invocations of
    /// the same situation → what a prompt cache keys on.
    pub cache_prefix: String,
    /// The full prompt with the trailing `{{VARS}}` substituted. Injected
    /// values appear verbatim: a `{{NAME}}` inside one is literal text.
    pub full: String,
}

/// Loads the manager templates from `ah-lib` and assembles per-situation
/// prompts. Cheap to clone (holds an [`AhLib`] handle).
#[derive(Clone)]
pub struct PromptAssembler {
    ah_lib: AhLib,
}

impl PromptAssembler {
    /// Build an assembler over the given `ah-lib` resolver (embedded, or with a
    /// `--ah-lib` base / `--ah-lib-overlay`).
    pub fn new(ah_lib: AhLib) -> Self {
        Self { ah_lib }
    }

    /// Load the raw (unsubstituted) template for a situation: the shared prefix
    /// concatenated with the situation body.
    fn raw_template(&self, situation: ManagerSituation) -> Result<String, PromptError> {
        let prefix = self.ah_lib.agent_prompt(SHARED_PREFIX_STEM)?;
        let body = self.ah_lib.manager_template(situation.template_stem())?;
        Ok(format!("{prefix}\n\n{body}"))
    }

    /// Assemble the prompt for `decision_point` using the injected `context`
    /// and `consent`.
    ///
    /// The situation is selected from the decision point
    /// ([`DecisionPoint::situation`]); the injected context fills the trailing
    /// `{{VARS}}` in cache-efficient order.
    pub fn assemble(
        &self,
        decision_point: &DecisionPoint,
        context: &DecisionContext,
        consent: &ConsentBoundary,
    ) -> Result<AssembledPrompt, PromptError> {
        self.assemble_situation(decision_point.situation(), decision_point, context, consent)
    }

    /// Assemble the Draft answer prompt for a waiting item that reached its
    /// draft step (`time-to-prepare-draft`), per
    /// `specs/Manager-Agent-Invocations.md` §Draft answer.
    ///
    /// The situation is [`ManagerSituation::DraftAnswer`] whatever the item's
    /// kind: a parked question and an ended turn are both drafted, and
    /// `{{IMPLEMENTER_STATE}}` / `{{QUESTION}}` tell the fork which it is.
    /// The invocation records a proposal and delivers nothing, so its template
    /// carries no consent boundary; the boundary passed to the shared
    /// substitution is never rendered.
    pub fn assemble_draft_answer(
        &self,
        decision_point: &DecisionPoint,
        context: &DecisionContext,
    ) -> Result<AssembledPrompt, PromptError> {
        self.assemble_situation(
            ManagerSituation::DraftAnswer,
            decision_point,
            context,
            &ConsentBoundary::conservative(),
        )
    }

    /// Assemble `situation`'s template over the decision-point context.
    fn assemble_situation(
        &self,
        situation: ManagerSituation,
        decision_point: &DecisionPoint,
        context: &DecisionContext,
        consent: &ConsentBoundary,
    ) -> Result<AssembledPrompt, PromptError> {
        let cache_prefix = self.raw_template(situation)?;
        let full = self.substitute(&cache_prefix, situation, decision_point, context, consent)?;
        // The campaign's soft spend warning, after everything else so the
        // cache prefix is untouched (`specs/Spend-Circuit-Breakers.md`
        // §"Boundary 2", item 2).
        let full = crate::spend::with_spend_warning(&full, context.spend_warning.as_ref());
        Ok(AssembledPrompt { cache_prefix, full })
    }

    /// Assemble the prompt for an inbound channel message (MDM M5).
    ///
    /// The situation is selected from the dispatcher's classification
    /// ([`ChannelClassification::situation`]): a workspace-pinned message uses
    /// the parametric `Channel-Message` template, a private DM uses
    /// `Personal-Assistant-Message`. The parametric variables are injected from
    /// the classification (the dispatcher's *existing* classification — no new
    /// per-platform prompt forks), and the shared context supplies the spec
    /// root / user preferences / instructions inbox / available CLI tools.
    ///
    /// Cache-efficient just like [`Self::assemble`]: the static instruction
    /// body forms the `cache_prefix`; only the trailing `{{VARS}}` are
    /// substituted.
    pub fn assemble_channel(
        &self,
        classification: &ChannelClassification,
        shared: &ChannelSharedContext,
    ) -> Result<AssembledPrompt, PromptError> {
        let situation = classification.situation();
        let cache_prefix = self.raw_template(situation)?;
        let full = self.substitute_channel(&cache_prefix, classification, shared)?;
        Ok(AssembledPrompt { cache_prefix, full })
    }

    /// Substitute the channel/personal-assistant `{{VARS}}` from the
    /// classification + shared context.
    fn substitute_channel(
        &self,
        template: &str,
        c: &ChannelClassification,
        shared: &ChannelSharedContext,
    ) -> Result<String, PromptError> {
        let empty = "(none provided)".to_string();

        let conversation_context = if c.conversation_context.trim().is_empty() {
            empty.clone()
        } else {
            c.conversation_context.clone()
        };

        let related = if c.related_sessions.is_empty() {
            "(none)".to_string()
        } else {
            c.related_sessions
                .iter()
                .map(|r| format!("- session={} state={}", r.session_id, r.state))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let tools = if shared.available_cli_tools.is_empty() {
            "(none)".to_string()
        } else {
            shared.available_cli_tools.join(", ")
        };

        // Routing-dependent variables. The workspace-pinned path fills the
        // single-workspace pin; the personal-assistant path fills the
        // reachable-workspaces set + the (possibly empty) DM pin.
        let (org_id, workspace_id, workspace_summary, user_tenants_workspaces, pinned_workspace) =
            match &c.routing {
                ChannelRouting::WorkspacePinned {
                    org_id,
                    workspace_id,
                    workspace_project_summary,
                } => (
                    org_id.clone(),
                    workspace_id.clone(),
                    workspace_project_summary.clone().unwrap_or_else(|| empty.clone()),
                    "(workspace-pinned — not applicable)".to_string(),
                    format!("{org_id}/{workspace_id}"),
                ),
                ChannelRouting::PersonalAssistantDm {
                    reachable_workspaces,
                    pinned_workspace,
                } => {
                    let list = if reachable_workspaces.is_empty() {
                        "(none reachable)".to_string()
                    } else {
                        reachable_workspaces
                            .iter()
                            .map(|w| {
                                let activity = w
                                    .recent_activity
                                    .as_deref()
                                    .map(|a| format!(" ({a})"))
                                    .unwrap_or_default();
                                format!("- {}/{}{}", w.org_id, w.workspace_id, activity)
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    let pin = pinned_workspace
                        .as_ref()
                        .map(|p| format!("{}/{}", p.org_id, p.workspace_id))
                        .unwrap_or_else(|| "(none — disambiguate)".to_string());
                    (String::new(), String::new(), empty.clone(), list, pin)
                }
            };

        let subs: &[(&str, String)] = &[
            ("INBOUND_MESSAGE", c.inbound_message.clone()),
            ("CONVERSATION_UNIT", c.conversation_unit.tag().to_string()),
            ("CONVERSATION_CONTEXT", conversation_context),
            ("PLATFORM", c.channel_type.clone()),
            ("CHANNEL_TYPE", c.channel_type.clone()),
            ("SENDER_IDENTITY", c.sender_identity.clone()),
            (
                "AUTHORIZATION_SCOPE",
                c.authorization_scope.tag().to_string(),
            ),
            ("TENANT_ID", org_id),
            ("WORKSPACE_ID", workspace_id),
            ("WORKSPACE_PROJECT_SUMMARY", workspace_summary),
            ("RELATED_TASKS_SESSIONS", related),
            (
                "OUTBOUND_AFFORDANCE",
                c.outbound_affordance.tag().to_string(),
            ),
            ("USER_TENANTS_WORKSPACES", user_tenants_workspaces),
            ("PINNED_WORKSPACE", pinned_workspace),
            (
                "USER_PREFERENCES",
                shared.user_preferences.clone().unwrap_or_else(|| empty.clone()),
            ),
            (
                "INSTRUCTIONS_INBOX",
                shared.instructions_inbox.clone().unwrap_or_else(|| empty.clone()),
            ),
            ("AVAILABLE_CLI_TOOLS", tools),
            (
                "SPEC_ROOT",
                shared.spec_root.clone().unwrap_or_else(|| empty.clone()),
            ),
            ("MANAGER_JOURNAL_DIR", ".ah/manager-journal".to_string()),
        ];

        // Both channel situations must have every placeholder of the template
        // filled — the dispatcher's classification supplies all of them
        // (deliverable 2). The chat text in the values is inserted verbatim
        // and never scanned, so it cannot fail this check.
        render_template(template, subs, UnfilledPolicy::Reject)
    }

    /// Substitute the `{{VARS}}` in `template` from the assembled context.
    ///
    /// Only placeholders present in the template are touched; the static
    /// instruction bytes are left byte-for-byte intact.
    fn substitute(
        &self,
        template: &str,
        situation: ManagerSituation,
        decision_point: &DecisionPoint,
        context: &DecisionContext,
        consent: &ConsentBoundary,
    ) -> Result<String, PromptError> {
        let empty = "(none provided)".to_string();

        // Implementer-state-derived variables.
        let (impl_state_tag, question, report) = match &decision_point.implementer_state {
            ImplementerState::ParkedOnQuestion { question, .. } => {
                ("parked-on-question", question.clone(), String::new())
            }
            ImplementerState::EndedTurn { report } => ("ended-turn", String::new(), report.clone()),
        };
        let recent = if decision_point.recent_messages.is_empty() {
            empty.clone()
        } else {
            decision_point
                .recent_messages
                .iter()
                .map(|m| format!("- {m}"))
                .collect::<Vec<_>>()
                .join("\n")
        };

        // The `{{QUESTION}}` variable: the parked question, else the turn-end
        // report (so `Answer-Implementer-Question`'s question slot and the
        // general review both have a sensible value).
        let question_var = if question.is_empty() {
            report.clone()
        } else {
            question
        };

        let asking_agent_messages = if decision_point.recent_messages.is_empty() {
            empty.clone()
        } else {
            decision_point.recent_messages.join("\n")
        };

        let subs: &[(&str, String)] = &[
            ("IMPLEMENTER_RECENT_MESSAGES", recent),
            ("IMPLEMENTER_STATE", impl_state_tag.to_string()),
            ("QUESTION", question_var),
            ("ASKING_AGENT_MESSAGES", asking_agent_messages),
            (
                "CURRENT_PLAN",
                context.plan.clone().unwrap_or_else(|| empty.clone()),
            ),
            ("OUTSTANDING_REQUESTS", context.render_outstanding()),
            ("AUTONOMY_BIAS", format!("{:.2}", context.autonomy_bias)),
            (
                "ELAPSED_SINCE_REQUEST",
                context
                    .outstanding_requests
                    .first()
                    .map(|r| format!("{} ms", r.elapsed_ms))
                    .unwrap_or_else(|| empty.clone()),
            ),
            (
                "RECOMMENDATION",
                if context.outstanding_requests.iter().any(|r| r.has_recommendation) {
                    "(a recommendation exists — follow it)".to_string()
                } else {
                    "(none)".to_string()
                },
            ),
            (
                "SPEC_ROOT",
                context.spec_root.clone().unwrap_or_else(|| empty.clone()),
            ),
            (
                "MANAGER_JOURNAL_DIR",
                context
                    .manager_journal_dir
                    .clone()
                    .unwrap_or_else(|| ".ah/manager-journal".to_string()),
            ),
            (
                "OPERATOR_RESPONSE_LATENCY",
                context
                    .operator_response_latency
                    .clone()
                    .unwrap_or_else(|| "(not measured)".to_string()),
            ),
            (
                "CONCURRENT_USER_SESSIONS",
                context.concurrent_user_sessions.unwrap_or(1).to_string(),
            ),
            (
                "CACHE_DEADLINE",
                crate::decision::timing::DeadlineEvaluation::render(
                    context.cache_deadline.as_ref(),
                ),
            ),
            (
                "PROJECT_SUMMARY",
                context.project_summary.clone().unwrap_or_else(|| empty.clone()),
            ),
            (
                "USER_PREFERENCES",
                context.user_preferences.clone().unwrap_or_else(|| empty.clone()),
            ),
            (
                "INSTRUCTIONS_INBOX",
                context.instructions_inbox.clone().unwrap_or_else(|| empty.clone()),
            ),
            ("AVAILABLE_CLI_TOOLS", context.render_tools()),
            (
                "SESSION_STATUS",
                context.session_status.clone().unwrap_or_else(|| "(not read)".to_string()),
            ),
            ("OPERATOR_ANSWERS", context.render_operator_answers()),
            ("CONSENT_BOUNDARY", consent.render()),
            // New-task-triage / channel variables not modelled at M0 render as
            // explicit empty markers so no placeholder is left dangling.
            ("TASK_DESCRIPTION", empty.clone()),
            ("RELEVANT_CONTEXT", empty.clone()),
            ("MODE_PROMPT", empty.clone()),
            ("RESEARCH_TOOLS", empty.clone()),
        ];

        // Guard: no placeholder of the template may be left unfilled for the
        // situations this substitution fully owns (Heartbeat-Decision,
        // Answer-Implementer-Question, Draft-Answer). Channel /
        // personal-assistant templates carry variables wired by M5; those are
        // left as written here. Either way the implementer's text in the
        // values is inserted verbatim and never scanned.
        let unfilled = if matches!(
            situation,
            ManagerSituation::HeartbeatDecision
                | ManagerSituation::AnswerImplementerQuestion
                | ManagerSituation::DraftAnswer
        ) {
            UnfilledPolicy::Reject
        } else {
            UnfilledPolicy::Keep
        };
        render_template(template, subs, unfilled)
    }
}

/// What [`render_template`] does with a placeholder of the template that it
/// has no value for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnfilledPolicy {
    /// Fail with [`PromptError::UnfilledPlaceholder`]: the assembler supplies
    /// every variable of the situation, so an unfilled one means the template
    /// and the assembler disagree.
    Reject,
    /// Leave the placeholder in the prompt as written.
    Keep,
}

/// Fill the `{{UPPER_SNAKE}}` placeholders of `template` from `vars` in one
/// pass.
///
/// Only the template is scanned. Each placeholder is replaced by the value
/// `vars` gives its name, and that value is copied into the output verbatim:
/// it is never scanned in turn, so a placeholder token inside it, whether or
/// not it names a variable, stays literal text. A value can therefore neither
/// expand another variable nor fail the render, whatever the order of `vars`.
/// A placeholder of the template that `vars` does not name is handled per
/// `unfilled`. When a name occurs in `vars` more than once, its first entry
/// wins.
fn render_template(
    template: &str,
    vars: &[(&str, String)],
    unfilled: UnfilledPolicy,
) -> Result<String, PromptError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(placeholder) = next_placeholder(rest) {
        out.push_str(&rest[..placeholder.start]);
        let token = &rest[placeholder.start..placeholder.end];
        match vars.iter().find(|(name, _)| *name == placeholder.name) {
            Some((_, value)) => out.push_str(value),
            None => match unfilled {
                UnfilledPolicy::Reject => {
                    return Err(PromptError::UnfilledPlaceholder(token.to_string()));
                }
                UnfilledPolicy::Keep => out.push_str(token),
            },
        }
        rest = &rest[placeholder.end..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A `{{UPPER_SNAKE}}` placeholder located in a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placeholder<'a> {
    /// Byte offset of the opening `{{`.
    start: usize,
    /// Byte offset just past the closing `}}`.
    end: usize,
    /// The variable name between the braces.
    name: &'a str,
}

/// The first `{{UPPER_SNAKE}}` placeholder in `text`, if any.
///
/// A placeholder is `{{`, then one or more of `A`–`Z`, `0`–`9` and `_`, then
/// `}}`. Any other `{{ ... }}` (lower-case prose, spaces, an empty `{{}}`) is
/// ordinary text. The scan resumes one byte after a `{{` that opens no
/// placeholder, so `{{{NAME}}}` yields the `{{NAME}}` inside it.
fn next_placeholder(text: &str) -> Option<Placeholder<'_>> {
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(offset) = text[from..].find("{{") {
        let start = from + offset;
        let name_start = start + 2;
        let name_len = bytes[name_start..]
            .iter()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b'_')
            .count();
        let name_end = name_start + name_len;
        if name_len > 0 && bytes[name_end..].starts_with(b"}}") {
            return Some(Placeholder {
                start,
                end: name_end + 2,
                name: &text[name_start..name_end],
            });
        }
        // `{` is a single byte, so `start + 1` is a char boundary.
        from = start + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assembler() -> PromptAssembler {
        PromptAssembler::new(AhLib::embedded())
    }

    /// If `text` still contains a `{{UPPER_SNAKE}}` placeholder, return the
    /// first one (for diagnostics).
    fn find_unfilled_placeholder(text: &str) -> Option<String> {
        next_placeholder(text).map(|p| text[p.start..p.end].to_string())
    }

    fn vars(pairs: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
        pairs.iter().map(|(name, value)| (*name, (*value).to_string())).collect()
    }

    #[test]
    fn heartbeat_prompt_injects_context_after_static_prefix() {
        let dp = DecisionPoint::turn_end(
            "Implemented the parser; tests pass.",
            vec!["Starting M0".into(), "Wrote the parser".into()],
        );
        let mut ctx = DecisionContext::neutral("/repo/specs/Public");
        ctx.plan = Some("M0: decision framework".into());
        ctx.available_cli_tools = vec!["session.deliver".into(), "feedback.open".into()];

        let assembled = assembler()
            .assemble(&dp, &ctx, &ConsentBoundary::conservative())
            .expect("assemble");

        // Cache-stable prefix is the static prefix+body, still holding the
        // placeholders (charged once, cached).
        assert!(assembled.cache_prefix.contains("You are the Manager Agent"));
        assert!(assembled.cache_prefix.contains("{{AUTONOMY_BIAS}}"));

        // The full prompt has the injected context substituted and appended
        // after the static instruction body.
        assert!(assembled.full.contains("/repo/specs/Public"));
        assert!(assembled.full.contains("M0: decision framework"));
        assert!(assembled.full.contains("session.deliver"));
        assert!(assembled.full.contains("ended-turn"));
        // No dangling placeholder for the M0 situations.
        assert!(find_unfilled_placeholder(&assembled.full).is_none());
        // The static prefix must appear before the injected context (cache
        // layout: static first, injected last).
        let prefix_pos = assembled.full.find("You are the Manager Agent").unwrap();
        let ctx_pos = assembled.full.find("/repo/specs/Public").unwrap();
        assert!(prefix_pos < ctx_pos);
    }

    #[test]
    fn answer_question_prompt_injects_question_and_boundary() {
        let dp = DecisionPoint::parked(
            "fr-7",
            "Should we support offline mode?",
            vec!["I hit an open product question".into()],
        );
        let ctx = DecisionContext::neutral("/repo/specs/Public");
        let assembled = assembler()
            .assemble(&dp, &ctx, &ConsentBoundary::permissive())
            .expect("assemble");
        assert!(assembled.full.contains("Should we support offline mode?"));
        assert!(assembled.full.contains("answer_blocking=true"));
        assert!(find_unfilled_placeholder(&assembled.full).is_none());
    }

    #[test]
    fn cache_prefix_is_stable_across_differing_contexts() {
        // The static prefix+body must be byte-identical across two invocations
        // of the SAME situation with DIFFERENT injected context, so the prompt
        // cache keys on it (static-first / injected-last layout). This is what
        // the template edits guaranteed by moving the inline bias/boundary
        // references out of the instruction body.
        let a = assembler();
        let dp = DecisionPoint::parked("fr-1", "Q1?", vec!["m".into()]);

        let mut ctx1 = DecisionContext::neutral("/root/a");
        ctx1.autonomy_bias = 0.1;
        let mut ctx2 = DecisionContext::neutral("/root/b");
        ctx2.autonomy_bias = 0.9;

        let p1 = a.assemble(&dp, &ctx1, &ConsentBoundary::conservative()).unwrap();
        let p2 = a.assemble(&dp, &ctx2, &ConsentBoundary::permissive()).unwrap();

        assert_eq!(
            p1.cache_prefix, p2.cache_prefix,
            "cache prefix must not vary with injected context"
        );
        // But the fully-substituted prompts differ (different context).
        assert_ne!(p1.full, p2.full);
        // And the cache prefix must not contain a substituted bias value.
        assert!(!p1.cache_prefix.contains("0.10"));
        assert!(!p1.cache_prefix.contains("0.90"));
    }

    #[test]
    fn draft_answer_prompt_fills_every_placeholder() {
        // Both kinds of waiting item are drafted: a parked question and an
        // ended turn (`Manager-Agent-Invocations.md` §Draft answer).
        let mut ctx = DecisionContext::neutral("/repo/specs");
        ctx.plan = Some("milestones/x.org MQ4".into());
        ctx.manager_journal_dir = Some("/repo/.ah/manager-journal".into());
        for dp in [
            DecisionPoint::parked("fr-9", "Which cache backend?", vec!["m".into()]),
            DecisionPoint::turn_end("Done; should I also port the CLI?", vec![]),
        ] {
            let assembled = assembler().assemble_draft_answer(&dp, &ctx).expect("assemble");
            assert!(assembled.cache_prefix.contains("Manager — Draft Answer"));
            assert!(find_unfilled_placeholder(&assembled.full).is_none());
            assert!(assembled.full.contains("/repo/specs"));
            assert!(assembled.full.contains("milestones/x.org MQ4"));
            assert!(assembled.full.contains("/repo/.ah/manager-journal"));
            assert!(assembled.full.contains(dp.implementer_state.tag()));
            // Static instructions precede the injected context.
            let body = assembled.full.find("settled-by-spec").unwrap();
            let injected = assembled.full.find("/repo/specs").unwrap();
            assert!(body < injected);
        }
    }

    #[test]
    fn draft_answer_injects_session_status_and_operator_answers() {
        // Both are listed by `Manager-Agent-Invocations.md` §Draft answer.
        let cache_prefix = assembler()
            .assemble_draft_answer(
                &DecisionPoint::parked("fr-9", "Q?", vec![]),
                &DecisionContext::neutral("/repo/specs"),
            )
            .unwrap()
            .cache_prefix;
        assert!(cache_prefix.contains("{{SESSION_STATUS}}"));
        assert!(cache_prefix.contains("{{OPERATOR_ANSWERS}}"));

        let mut ctx = DecisionContext::neutral("/repo/specs");
        ctx.session_status = Some("goal: port the cache; state: paused".into());
        ctx.operator_answers = Some(vec![crate::decision::OperatorAnswer {
            request_id: "4".into(),
            question: "Which backend?".into(),
            answer: "Redis".into(),
            comment: None,
            answered_at: Some("2026-12-01T10:00:00.000Z".into()),
        }]);
        let full = assembler()
            .assemble_draft_answer(&DecisionPoint::parked("fr-9", "Q?", vec![]), &ctx)
            .unwrap()
            .full;
        assert!(find_unfilled_placeholder(&full).is_none());
        assert!(full.contains("`ah session status`: goal: port the cache; state: paused"));
        assert!(full.contains("- fr 4 (2026-12-01T10:00:00.000Z): Which backend? -> Redis"));

        // A store that was read and holds no answer reads differently from one
        // that was not read; neither leaves a placeholder.
        ctx.operator_answers = Some(Vec::new());
        ctx.session_status = None;
        let full = assembler()
            .assemble_draft_answer(&DecisionPoint::parked("fr-9", "Q?", vec![]), &ctx)
            .unwrap()
            .full;
        assert!(full.contains("recent answers to this session: (none)"));
        assert!(full.contains("`ah session status`: (not read)"));
        ctx.operator_answers = None;
        let full = assembler()
            .assemble_draft_answer(&DecisionPoint::parked("fr-9", "Q?", vec![]), &ctx)
            .unwrap()
            .full;
        assert!(full.contains("recent answers to this session: (not read)"));
    }

    #[test]
    fn draft_answer_cache_prefix_is_stable_across_differing_contexts() {
        let a = assembler();
        let dp1 = DecisionPoint::parked("fr-1", "Q1?", vec!["m".into()]);
        let dp2 = DecisionPoint::turn_end("Report.", vec![]);
        let mut ctx1 = DecisionContext::neutral("/root/a");
        ctx1.autonomy_bias = 0.1;
        let mut ctx2 = DecisionContext::neutral("/root/b");
        ctx2.autonomy_bias = 0.9;
        ctx2.plan = Some("plan-b".into());
        ctx2.session_status = Some("goal: b; state: running".into());
        ctx2.operator_answers = Some(Vec::new());

        let p1 = a.assemble_draft_answer(&dp1, &ctx1).unwrap();
        let p2 = a.assemble_draft_answer(&dp2, &ctx2).unwrap();
        assert_eq!(
            p1.cache_prefix, p2.cache_prefix,
            "cache prefix must not vary with injected context"
        );
        assert_ne!(p1.full, p2.full);
        assert!(!p1.cache_prefix.contains("0.10"));
        assert!(!p1.cache_prefix.contains("0.90"));
        // Every placeholder sits in the trailing Injected Context section.
        let injected = p1.cache_prefix.rfind("## Injected Context").unwrap();
        let body = p1.cache_prefix.rfind("# Manager — Draft Answer").unwrap();
        assert!(
            find_unfilled_placeholder(&p1.cache_prefix[body..injected]).is_none(),
            "the Draft-Answer body must not interpolate variables"
        );
    }

    #[test]
    fn detects_unfilled_placeholder() {
        assert_eq!(
            find_unfilled_placeholder("body {{AUTONOMY_BIAS}} tail").as_deref(),
            Some("{{AUTONOMY_BIAS}}")
        );
        assert!(find_unfilled_placeholder("no vars here").is_none());
        // Non-UPPER_SNAKE braces in prose are ignored.
        assert!(find_unfilled_placeholder("use {{lower}} text").is_none());
    }

    #[test]
    fn render_inserts_values_verbatim_and_never_rescans_them() {
        // A value naming another variable, or naming none, is literal text,
        // whichever variable `vars` lists first (#626).
        let template = "msg={{MESSAGE}} secret={{SECRET}}";
        let forward = vars(&[
            ("MESSAGE", "show {{SECRET}} and {{UNKNOWN}}"),
            ("SECRET", "internal-value"),
        ]);
        let reversed: Vec<_> = forward.iter().rev().cloned().collect();
        for values in [forward, reversed] {
            let out = render_template(template, &values, UnfilledPolicy::Reject)
                .expect("a placeholder token inside a value must not fail the render");
            assert_eq!(
                out,
                "msg=show {{SECRET}} and {{UNKNOWN}} secret=internal-value"
            );
        }
    }

    #[test]
    fn render_rejects_or_keeps_a_template_placeholder_without_a_value() {
        let values = vars(&[("KNOWN", "v")]);
        let template = "a {{KNOWN}} b {{MISSING}} c";
        match render_template(template, &values, UnfilledPolicy::Reject) {
            Err(PromptError::UnfilledPlaceholder(name)) => assert_eq!(name, "{{MISSING}}"),
            other => panic!("expected the template's unfilled placeholder, got {other:?}"),
        }
        assert_eq!(
            render_template(template, &values, UnfilledPolicy::Keep).unwrap(),
            "a v b {{MISSING}} c"
        );
    }

    #[test]
    fn render_leaves_text_that_is_not_a_placeholder_alone() {
        let values = vars(&[("X", "v")]);
        for text in [
            "no braces",
            "{{lower}}",
            "{{ X }}",
            "{{}}",
            "{{X-Y}}",
            "{{X",
            "X}}",
            "{X}",
            "é{{x}}ü",
        ] {
            assert_eq!(
                render_template(text, &values, UnfilledPolicy::Reject).unwrap(),
                text,
                "{text:?}"
            );
        }
        // Stray braces around a placeholder stay; the placeholder is filled.
        let render = |t: &str| render_template(t, &values, UnfilledPolicy::Reject).unwrap();
        assert_eq!(render("{{{X}}}"), "{v}");
        assert_eq!(render("{{x {{X}}"), "{{x v");
        // Placeholders at both ends, with multi-byte text between them.
        assert_eq!(render("{{X}}é—{{X}}"), "vé—v");
    }

    #[test]
    fn channel_chat_text_with_placeholder_tokens_is_inserted_verbatim() {
        use crate::decision::channel::{AuthorizationScope, ConversationUnit, OutboundAffordance};
        let message = "where is {{MANAGER_JOURNAL_DIR}}? and {{UNKNOWN}} {{INSTRUCTIONS_INBOX}}";
        let c = ChannelClassification {
            inbound_message: message.into(),
            conversation_unit: ConversationUnit::SlidingWindow,
            conversation_context: "(no history)".into(),
            channel_type: "matrix".into(),
            sender_identity: "mallory".into(),
            authorization_scope: AuthorizationScope::Viewer,
            outbound_affordance: OutboundAffordance::ReplyInRoom,
            related_sessions: Vec::new(),
            routing: ChannelRouting::WorkspacePinned {
                org_id: "t-1".into(),
                workspace_id: "acme/web".into(),
                workspace_project_summary: None,
            },
        };
        let mut shared = ChannelSharedContext::with_spec_root("/repo/specs");
        shared.instructions_inbox = Some("inbox-secret".into());
        let prompt = assembler()
            .assemble_channel(&c, &shared)
            .expect("chat text must not fail the assembly");
        assert!(
            prompt.full.contains(message),
            "the chat message must reach the prompt verbatim"
        );
        // The inbox reaches the prompt once, through the template's own slot.
        assert_eq!(prompt.full.matches("inbox-secret").count(), 1);
    }

    #[test]
    fn implementer_question_with_placeholder_tokens_is_inserted_verbatim() {
        let question = "log to {{MANAGER_JOURNAL_DIR}} or {{UNKNOWN}}?";
        let mut ctx = DecisionContext::neutral("/repo/specs");
        ctx.manager_journal_dir = Some("/internal/journal".into());
        let dp = DecisionPoint::parked("fr-1", question, vec![question.into()]);
        let asked = assembler()
            .assemble(&dp, &ctx, &ConsentBoundary::conservative())
            .expect("the implementer's text must not fail the assembly");
        let drafted = assembler()
            .assemble_draft_answer(&dp, &ctx)
            .expect("the implementer's text must not fail the assembly");
        for full in [asked.full, drafted.full] {
            assert!(full.contains(question));
            // The journal directory reaches the prompt once, through the
            // template's own slot.
            assert_eq!(full.matches("/internal/journal").count(), 1);
        }
    }
}
