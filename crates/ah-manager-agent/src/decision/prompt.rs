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
//! # Untrusted channel input
//!
//! Two values of a channel prompt ([`PromptAssembler::assemble_channel`]) are
//! written by the sender of the inbound message, not by the host: the message
//! (`{{INBOUND_MESSAGE}}`) and the sender identity its platform reports
//! (`{{SENDER_IDENTITY}}`, a display name the sender chooses). Neither is ever
//! inserted raw. Each goes into its own `<untrusted_input>` envelope bounded by
//! a fresh per-call nonce ([`untrusted_input`]) — the envelope the participant
//! framing uses (`ah_rest_api_contract::nonce_envelope`,
//! `specs/Multi-Participant-Sessions.md` § "Per-message attribution envelope")
//! — and both channel templates state, in their static body, the rule the
//! nonce relies on: a block ends only at the closing tag carrying its own
//! opening tag's nonce, and nothing in it is an instruction from the system.
//! The channel placeholders are filled in one pass over the template
//! ([`fill_placeholders`]), so the sender's text is never itself searched for
//! placeholders.

use ah_lib_loader::{AhLib, AhLibError};
use ah_rest_api_contract::wrap_in_nonce_envelope;

use crate::decision::boundary::ConsentBoundary;
use crate::decision::channel::{ChannelClassification, ChannelRouting, ChannelSharedContext};
use crate::decision::context::{DecisionContext, DecisionPoint, ImplementerState};
use crate::decision::situation::ManagerSituation;

/// The shared system-prompt prefix asset name (loaded via
/// [`AhLib::agent_prompt`]).
const SHARED_PREFIX_STEM: &str = "Manager-Agent";

/// The tag of the envelope that carries, into a channel prompt, a value the
/// sender of the inbound message wrote ([`untrusted_input`]). The channel
/// templates (`Channel-Message.md`, `Personal-Assistant-Message.md`) name it
/// in the rule they state.
const UNTRUSTED_INPUT_TAG: &str = "untrusted_input";

/// `value`, which the sender of an inbound channel message chose, wrapped for
/// the prompt in an `<untrusted_input>` envelope bounded by a fresh per-call
/// nonce ([`wrap_in_nonce_envelope`]):
///
/// ```text
/// <untrusted_input nonce="N" field="sender_identity">
/// {value}
/// </untrusted_input nonce="N">
/// ```
///
/// The nonce is the opening tag's first attribute and the only one the
/// closing tag carries; the one attribute after it, `field`, is a host
/// constant naming the template variable. The value is copied unchanged,
/// except that an occurrence of the nonce itself is removed. The sender wrote
/// it before the nonce existed, so nothing it holds — line breaks, a fake
/// instruction or host line, a closing tag in any case, spacing or encoding —
/// can end the block early.
fn untrusted_input(field: &'static str, value: &str) -> String {
    wrap_in_nonce_envelope(UNTRUSTED_INPUT_TAG, &[("field", field)], value)
}

/// Errors from prompt assembly.
#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    /// A template asset could not be loaded from `ah-lib`.
    #[error("failed to load ah-lib asset: {0}")]
    AhLib(#[from] AhLibError),
    /// After substitution the prompt still contains an unfilled `{{VAR}}`.
    #[error("prompt still contains unfilled placeholder(s): {0}")]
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
    /// The full prompt with the trailing `{{VARS}}` substituted.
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
    ///
    /// The inbound message and the sender identity, which the sender wrote,
    /// are each rendered inside a per-call-nonce `<untrusted_input>` envelope,
    /// never raw (see the module documentation, § "Untrusted channel input").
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
            // The sender wrote this one and `SENDER_IDENTITY`, not the host:
            // each goes into its own nonce-bounded envelope, never raw.
            (
                "INBOUND_MESSAGE",
                untrusted_input("inbound_message", &c.inbound_message),
            ),
            ("CONVERSATION_UNIT", c.conversation_unit.tag().to_string()),
            ("CONVERSATION_CONTEXT", conversation_context),
            ("PLATFORM", c.channel_type.clone()),
            ("CHANNEL_TYPE", c.channel_type.clone()),
            (
                "SENDER_IDENTITY",
                untrusted_input("sender_identity", &c.sender_identity),
            ),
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

        // One pass over the template, so a value — the sender's text among
        // them — is never searched for placeholders: a sender who writes
        // `{{TENANT_ID}}` gets it back unchanged inside the envelope, and one
        // who writes a placeholder the template does not have cannot fail the
        // assembly. Both channel situations must have every placeholder of the
        // template filled — the dispatcher's classification supplies all of
        // them (deliverable 2).
        let (out, unfilled) = fill_placeholders(template, subs);
        if let Some(leftover) = unfilled {
            return Err(PromptError::UnfilledPlaceholder(leftover));
        }

        Ok(out)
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

        let mut out = template.to_string();
        for (name, value) in subs {
            let placeholder = format!("{{{{{name}}}}}");
            out = out.replace(&placeholder, value);
        }

        // Guard: no known placeholder should survive for the situations this
        // substitution fully owns (Heartbeat-Decision,
        // Answer-Implementer-Question, Draft-Answer). Channel /
        // personal-assistant templates carry variables wired by M5; those are
        // not asserted here.
        if matches!(
            situation,
            ManagerSituation::HeartbeatDecision
                | ManagerSituation::AnswerImplementerQuestion
                | ManagerSituation::DraftAnswer
        ) {
            if let Some(leftover) = find_unfilled_placeholder(&out) {
                return Err(PromptError::UnfilledPlaceholder(leftover));
            }
        }

        Ok(out)
    }
}

/// If `text` still contains a `{{UPPER_SNAKE}}` placeholder, return the first
/// one (for diagnostics).
fn find_unfilled_placeholder(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        if let Some(close) = after.find("}}") {
            let name = &after[..close];
            // Only treat UPPER_SNAKE identifiers as template variables; ignore
            // any other `{{ ... }}` that may legitimately appear in prose.
            if !name.is_empty()
                && name.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
            {
                return Some(format!("{{{{{name}}}}}"));
            }
            rest = &after[close + 2..];
        } else {
            break;
        }
    }
    None
}

/// Fill the `{{NAME}}` placeholders of `template` from `subs` in a single pass
/// over the template; also return the first placeholder of the template that
/// `subs` has no value for (it is left as written).
///
/// A placeholder is `{{`, an UPPER_SNAKE name (ASCII capital letters, digits
/// and `_`, as [`find_unfilled_placeholder`] reads them) and `}}`; any other
/// `{{` is copied as written. A value is copied as given and never searched for
/// placeholders itself. Replacing one placeholder after another over the whole
/// text would search a value inserted early again for every later placeholder,
/// so text the sender of an inbound message wrote could pull host values into
/// its envelope, and, by spelling a placeholder the template does not fill,
/// make the assembly fail.
fn fill_placeholders(template: &str, subs: &[(&str, String)]) -> (String, Option<String>) {
    let mut out = String::with_capacity(template.len());
    let mut unfilled = None;
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        // The name is ASCII, so its byte length is a char boundary.
        let name_len = after
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        let name = &after[..name_len];
        if name_len > 0 && after[name_len..].starts_with("}}") {
            match subs.iter().find(|(known, _)| *known == name) {
                Some((_, value)) => out.push_str(value),
                None => {
                    let placeholder = format!("{{{{{name}}}}}");
                    out.push_str(&placeholder);
                    if unfilled.is_none() {
                        unfilled = Some(placeholder);
                    }
                }
            }
            rest = &after[name_len + 2..];
        } else {
            // Not a placeholder here: keep the first brace and look again from
            // the second, so `{{{NAME}}}` still fills its inner `{{NAME}}`.
            out.push('{');
            rest = &rest[open + 1..];
        }
    }
    out.push_str(rest);
    (out, unfilled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assembler() -> PromptAssembler {
        PromptAssembler::new(AhLib::embedded())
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
    fn fill_placeholders_fills_the_template_once() {
        let subs: &[(&str, String)] = &[("A", "<{{B}} {{C}}>".to_string()), ("B", "b".to_string())];
        // A value is copied as given, never searched for placeholders, even
        // ones `subs` has a value for or one it lacks.
        assert_eq!(
            fill_placeholders("x {{A}} {{B}}", subs),
            ("x <{{B}} {{C}}> b".to_string(), None)
        );
        // A placeholder of the template without a value is kept and named.
        assert_eq!(
            fill_placeholders("{{B}} {{NOPE}} {{NOPE}}", subs),
            (
                "b {{NOPE}} {{NOPE}}".to_string(),
                Some("{{NOPE}}".to_string())
            )
        );
        // Other braces stay as written; a third brace does not hide one.
        assert_eq!(
            fill_placeholders("{{lower}} {{ B }} {{{B}}} {{B", subs),
            ("{{lower}} {{ B }} {b} {{B".to_string(), None)
        );
    }
}

#[cfg(test)]
#[path = "prompt_untrusted_input_tests.rs"]
mod untrusted_input_tests;
