// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The halt mechanism catalogue: the closed list of reasons a session stops
//! that Agent Harbor already covers (`specs/Halt-Mechanisms.md`).
//!
//! An investigating agent judges "is this halt new?" against exactly this
//! list ([`Halt-Discovery.md` § Investigation of silent sessions]): a cause
//! that matches an entry is a `known:<mechanism-id>` verdict, and one that
//! matches none is `novel` and becomes a bug report. Duplicate folding keys
//! on the same id, so two occurrences of one mechanism reach one issue.
//!
//! # Why the list is here as well as in the spec
//!
//! `known:<mechanism-id>` is validated in processes that do not ship the
//! specs directory — the recorder that writes the verdict into the AHR file,
//! and the CLI the investigator writes it with. A verdict naming an id
//! nobody can resolve is worse than no verdict, so the vocabulary has to be
//! data in the binary.
//!
//! The duplication is **checked, not trusted**: the tests below read
//! `specs/Halt-Mechanisms.md` out of the source tree and fail when the two
//! disagree in either direction, and three of the six families are generated
//! from the closed Rust enums that produce them ([`crate::BlockedCategory`],
//! [`crate::interactive::PromptFamily`],
//! [`crate::evidence::BehaviourPattern`]), so a new detector variant cannot
//! be added without its catalogue entry.
//!
//! [`Halt-Discovery.md` § Investigation of silent sessions]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/Halt-Discovery.md

/// One catalogued halting mechanism.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HaltMechanism {
    /// `<family>.<slug>`: the id a `known:` verdict names. Lower-case over
    /// `[a-z0-9_]` with exactly one dot.
    pub id: &'static str,
    /// One line saying how this mechanism presents, for a reader deciding
    /// whether the evidence matches it.
    pub signature: &'static str,
    /// The spec section of the detector that covers it, as
    /// `<file> § <section>`. Prose, for a human and for an issue's
    /// `* Expected` citation; never parsed.
    pub detector: &'static str,
}

/// Every catalogued mechanism, in the order `specs/Halt-Mechanisms.md` lists
/// them.
///
/// Adding one means editing this list **and** that file, in one change; the
/// tests below refuse either half alone.
pub const HALT_MECHANISMS: &[HaltMechanism] = &[
    // `hang.` — a command the agent ran stopped making progress.
    HaltMechanism {
        id: "hang.interactive",
        signature: "a command's thread is blocked reading a TTY: it wants a person to type",
        detector: "Agent-Anti-Halting.md § \"Blocked-On-What\" Detection (L0/L1)",
    },
    HaltMechanism {
        id: "hang.deadlock_or_contention",
        signature: "threads blocked on futexes or mutexes with no progress across samples",
        detector: "Agent-Anti-Halting.md § Multi-Sample Stack Classification (L2)",
    },
    HaltMechanism {
        id: "hang.network",
        signature: "a thread blocked reading a socket: an unanswered request or a missing timeout",
        detector: "Agent-Anti-Halting.md § Network Hang Diagnosis (L3)",
    },
    HaltMechanism {
        id: "hang.waiting_for_event",
        signature: "a thread parked in poll/epoll_wait/select for an event that never arrives",
        detector: "Agent-Anti-Halting.md § \"Blocked-On-What\" Detection (L0/L1)",
    },
    HaltMechanism {
        id: "hang.file_io",
        signature: "a thread blocked on a regular file: wedged storage, or a FIFO nobody opens",
        detector: "Agent-Anti-Halting.md § \"Blocked-On-What\" Detection (L0/L1)",
    },
    HaltMechanism {
        id: "hang.resource_wait",
        signature: "a thread blocked on a semaphore, message queue or other IPC object",
        detector: "Agent-Anti-Halting.md § \"Blocked-On-What\" Detection (L0/L1)",
    },
    HaltMechanism {
        id: "hang.busy_loop",
        signature: "a runnable thread burning a core with no syscalls and no output",
        detector: "Agent-Anti-Halting.md § Multi-Sample Stack Classification (L2)",
    },
    HaltMechanism {
        id: "hang.unknown",
        signature: "a command past its deadline that the diagnostic ladder could not classify",
        detector: "Agent-Anti-Halting.md § Diagnostic Escalation Ladder",
    },
    // `prompt.` — a command is waiting for a person to type.
    HaltMechanism {
        id: "prompt.yes_no",
        signature: "a bracketed or parenthesised yes/no choice: [y/n], [Y/N], (y/N)",
        detector: "Agent-Anti-Halting.md § Detection Mechanisms",
    },
    HaltMechanism {
        id: "prompt.password",
        signature: "a password, passphrase or PIN prompt, including SSH's",
        detector: "Agent-Anti-Halting.md § Secret Input Path for Interactive Prompts",
    },
    HaltMechanism {
        id: "prompt.privilege_escalation",
        signature: "`[sudo] password for …`: an escalation waiting on a secret the session has not got",
        detector: "Agent-Anti-Halting.md § Secret Input Path for Interactive Prompts",
    },
    HaltMechanism {
        id: "prompt.continuation",
        signature: "a pager or pause: \"Press … to continue\", \"Type … to continue\"",
        detector: "Agent-Anti-Halting.md § Proactive Non-Interactive Defaults",
    },
    HaltMechanism {
        id: "prompt.confirmation",
        signature: "a free-form confirmation: \"Are you sure\", \"Continue?\", \"Proceed?\"",
        detector: "Agent-Anti-Halting.md § Detection Mechanisms",
    },
    HaltMechanism {
        id: "prompt.commit_message",
        signature: "a version-control tool waiting for a commit message on the TTY",
        detector: "Agent-Anti-Halting.md § Proactive Non-Interactive Defaults",
    },
    HaltMechanism {
        id: "prompt.destructive_action",
        signature: "a confirmation before overwriting, deleting or replacing",
        detector: "Agent-Anti-Halting.md § Detection Mechanisms",
    },
    HaltMechanism {
        id: "prompt.configured",
        signature: "a prompt matched only by an operator's `[anti_halting] interactive_patterns`",
        detector: "Agent-Anti-Halting.md § Configuration",
    },
    // `behaviour.` — the agent itself is not getting anywhere.
    HaltMechanism {
        id: "behaviour.command_loop",
        signature: "the same command run over and over with almost no difference between runs",
        detector: "Agent-Anti-Halting.md § Agent Loop Detector",
    },
    HaltMechanism {
        id: "behaviour.read_loop",
        signature: "the same file read over and over with no edit between the reads",
        detector: "Agent-Anti-Halting.md § Agent Loop Detector",
    },
    HaltMechanism {
        id: "behaviour.test_loop",
        signature: "the same test run over and over with the same failure",
        detector: "Agent-Anti-Halting.md § Agent Loop Detector",
    },
    HaltMechanism {
        id: "behaviour.oscillation",
        signature: "two or more actions alternating, A->B->A->B, for several complete cycles",
        detector: "Agent-Anti-Halting.md § Agent Loop Detector",
    },
    HaltMechanism {
        id: "behaviour.complete_stall",
        signature: "no activity of any kind for the stall timeout: no command, no edit, no turn",
        detector: "Agent-Anti-Halting.md § Agent Thinking Stall Detector",
    },
    HaltMechanism {
        id: "behaviour.analysis_paralysis",
        signature: "model turns accumulate with no workspace change",
        detector: "Agent-Anti-Halting.md § Agent Thinking Stall Detector",
    },
    HaltMechanism {
        id: "behaviour.research_loop",
        signature: "files read without a single file written",
        detector: "Agent-Anti-Halting.md § Agent Thinking Stall Detector",
    },
    HaltMechanism {
        id: "behaviour.thrashing",
        signature: "the same files written and deleted in cycles, with no net change",
        detector: "Agent-Anti-Halting.md § Agent Thinking Stall Detector",
    },
    // `safety.` — the agent's own confirmation screen.
    HaltMechanism {
        id: "safety.critical_path",
        signature: "rm/rmdir on the filesystem root, a direct child of /, or the home directory",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.working_directory",
        signature: "rm/rmdir on a working directory of the session or an ancestor of one",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.possibly_empty_variable",
        signature: "rm -rf \"$VAR\"/*: a target that becomes / if the variable is unset",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.unresolvable_target",
        signature: "a glob, a .. chain or a command substitution the agent cannot resolve statically",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.ask_rule",
        signature: "a tool matched by an explicit `ask` permission rule the session inherited",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.user_question",
        signature: "AskUserQuestion, or an MCP tool marked requiresUserInteraction",
        detector: "Agent-Question-Automation.md",
    },
    HaltMechanism {
        id: "safety.reads_outside_working_dirs",
        signature: "a read outside the working directories under blockReadsOutsideWorkingDirectories",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    HaltMechanism {
        id: "safety.workspace_trust",
        signature: "the workspace trust dialog on first entry into an untrusted directory",
        detector: "Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode",
    },
    // `command.` — the substrate's own limits on a command.
    HaltMechanism {
        id: "command.timeout",
        signature: "a foreground command outlives its deadline and never terminates",
        detector: "Agent-Anti-Halting.md § Process Timeout Delivery and Periodic Backoff",
    },
    HaltMechanism {
        id: "command.output_flood",
        signature: "a command floods the agent's context past the output guard's ceilings",
        detector: "Agent-Anti-Halting.md § Output Guard (Context Overflow Prevention)",
    },
    // `provider.` — the provider ended the turn.
    HaltMechanism {
        id: "provider.overload",
        signature: "server_is_overloaded past the proxy's retry budget: the agent sees \"at capacity\"",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.context_length_exceeded",
        signature: "the request is longer than the model's context window",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.insufficient_quota",
        signature: "the account has no quota left for this model",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.credit_balance_exhausted",
        signature: "the account's prepaid credit is spent",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.organization_spend_limit_exceeded",
        signature: "the organization's spend limit stopped the request",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.project_spend_limit_exceeded",
        signature: "the project's spend limit stopped the request",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.usage_not_included",
        signature: "the plan does not include this model or this kind of usage",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.usage_limit_reached",
        signature: "a 429 whose window will clear, but not within this turn",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.policy_rejection",
        signature: "the provider refused the request on policy grounds",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
    HaltMechanism {
        id: "provider.invalid_request",
        signature: "a 400 the provider will reject identically every time",
        detector: "Halt-Discovery.md § Provider overload absorption",
    },
];

/// The catalogued mechanism with this id, or `None`.
///
/// This is the whole of the `known:` vocabulary: a verdict naming anything
/// else is malformed, not merely unrecognised.
#[must_use]
pub fn mechanism(id: &str) -> Option<&'static HaltMechanism> {
    HALT_MECHANISMS.iter().find(|entry| entry.id == id)
}

/// Whether `id` names a catalogued mechanism.
#[must_use]
pub fn is_catalogued(id: &str) -> bool {
    mechanism(id).is_some()
}

/// The silence classes, which are deliberately **not** mechanisms.
///
/// They are what the cause-agnostic detector could see before anyone knew
/// the cause — the investigation's input, not its answer — so an id of the
/// form `silence.<class>` is rejected rather than resolved. Kept here so the
/// rejection can name the mistake instead of saying "unknown id"; see
/// `specs/Halt-Mechanisms.md` § "What the silence classes are, and why they
/// are not entries".
pub const SILENCE_CLASSES: &[&str] = &[
    "awaiting_upstream",
    "awaiting_tool",
    "error_returned",
    "turn_ended",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockedCategory;
    use crate::evidence::BehaviourPattern;
    use crate::interactive::PromptFamily;

    /// `specs/Halt-Mechanisms.md`, read out of the source tree.
    fn catalogue_spec() -> String {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/Halt-Mechanisms.md");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    }

    /// The ids the spec's tables list, in order: the first cell of every row
    /// whose first cell is a single `` `code span` `` holding a dotted id.
    fn ids_in_spec(spec: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for line in spec.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix('|') else {
                continue;
            };
            let Some(first) = rest.split('|').next() else {
                continue;
            };
            let cell = first.trim();
            let Some(inner) = cell.strip_prefix('`').and_then(|c| c.strip_suffix('`')) else {
                continue;
            };
            // A row of the ID scheme table names a family (`hang.`), not a
            // mechanism: it ends with the dot and has no slug.
            if inner.ends_with('.') {
                continue;
            }
            if inner.contains('.')
                && inner
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
            {
                ids.push(inner.to_string());
            }
        }
        ids
    }

    /// Every id is well formed: lower-case `[a-z0-9_]`, exactly one dot, a
    /// non-empty family and slug, and unique.
    #[test]
    #[serial_test::parallel(env)]
    fn ids_are_well_formed_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for entry in HALT_MECHANISMS {
            let (family, slug) = entry
                .id
                .split_once('.')
                .unwrap_or_else(|| panic!("{:?} has no family.slug split", entry.id));
            assert!(!family.is_empty(), "{:?} has an empty family", entry.id);
            assert!(!slug.is_empty(), "{:?} has an empty slug", entry.id);
            assert!(
                !slug.contains('.'),
                "{:?} has more than one dot; an id is <family>.<slug>",
                entry.id
            );
            assert!(
                entry
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.'),
                "{:?} is not lower-case over [a-z0-9_.]",
                entry.id
            );
            assert!(seen.insert(entry.id), "{:?} is catalogued twice", entry.id);
            assert!(
                !entry.signature.is_empty() && !entry.detector.is_empty(),
                "{:?} has no signature or no detector",
                entry.id
            );
        }
    }

    /// The three families generated from closed enums hold exactly one entry
    /// per variant, with the id the variant's slug implies.
    ///
    /// # What this enforces, exactly
    ///
    /// For each of the three families: the catalogue holds one entry per
    /// member of the enum's `ALL`, in order, with the id that member's slug
    /// implies. An entry with no `ALL` member behind it fails, an `ALL`
    /// member with no entry fails, and a reordering fails.
    ///
    /// # What it does not
    ///
    /// `ALL` is a hand-written `const`, and nothing the compiler provides
    /// counts an enum's variants on stable Rust. So a variant added to
    /// [`BlockedCategory`], [`PromptFamily`] or [`BehaviourPattern`] and
    /// *left out of `ALL`* is not compared here, and this test passes. What
    /// catches it instead is the variant's own obligation elsewhere: each of
    /// these enums has at least one exhaustive `match` in the lib
    /// (`BlockedCategory::slug`/`code`, `PromptFamily::code`,
    /// `BehaviourPattern::code`), so the variant does not **compile** until
    /// someone writes its slug — at which point omitting it from `ALL` is a
    /// visible omission next to the line they just wrote rather than an
    /// invisible one.
    ///
    /// Making the stronger claim true needs a derived variant count
    /// (`strum::EnumCount`), which is one dependency line here and a
    /// refreshed `platform/Cargo.lock` in the sibling workspace, since
    /// `ah-hang-diag` is in its lock too. That is recorded rather than done
    /// silently; the duplicate check below is the part that needed no
    /// dependency.
    #[test]
    #[serial_test::parallel(env)]
    fn every_closed_detector_vocabulary_is_catalogued_exactly_once() {
        // Each `ALL` is a set, not just a list: a duplicate entry would make
        // the length agree with the catalogue while hiding a variant that is
        // missing from both.
        for (name, slugs) in [
            (
                "BlockedCategory",
                Vec::from_iter(BlockedCategory::ALL.iter().map(|c| c.slug())),
            ),
            (
                "PromptFamily",
                Vec::from_iter(PromptFamily::ALL.iter().map(|f| f.code())),
            ),
            (
                "BehaviourPattern",
                Vec::from_iter(BehaviourPattern::ALL.iter().map(|p| p.code())),
            ),
        ] {
            let mut unique = slugs.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(
                unique.len(),
                slugs.len(),
                "{name}::ALL lists a variant twice"
            );
        }
        let expect = |family: &str, slugs: Vec<String>| {
            let catalogued: Vec<&str> = HALT_MECHANISMS
                .iter()
                .map(|entry| entry.id)
                .filter(|id| id.starts_with(&format!("{family}.")))
                .collect();
            let wanted: Vec<String> = slugs.iter().map(|slug| format!("{family}.{slug}")).collect();
            assert_eq!(
                catalogued, wanted,
                "the `{family}.` family must be exactly its enum's variants, in order"
            );
        };
        expect(
            "hang",
            BlockedCategory::ALL.iter().map(|c| c.slug().to_string()).collect(),
        );
        expect(
            "prompt",
            PromptFamily::ALL.iter().map(|f| f.code().to_string()).collect(),
        );
        expect(
            "behaviour",
            BehaviourPattern::ALL.iter().map(|p| p.code().to_string()).collect(),
        );
    }

    /// `specs/Halt-Mechanisms.md` and [`HALT_MECHANISMS`] list the same ids
    /// in the same order. Either half alone fails.
    #[test]
    #[serial_test::parallel(env)]
    fn the_spec_and_the_code_list_the_same_mechanisms() {
        let spec = catalogue_spec();
        let in_spec = ids_in_spec(&spec);
        let in_code: Vec<String> =
            HALT_MECHANISMS.iter().map(|entry| entry.id.to_string()).collect();
        assert_eq!(
            in_spec, in_code,
            "specs/Halt-Mechanisms.md and halt_mechanisms::HALT_MECHANISMS disagree; a \
             mechanism is added to both in one change"
        );
    }

    /// A `silence.*` id is not a mechanism, and the classes it would name
    /// are the ones the detector really produces.
    #[test]
    #[serial_test::parallel(env)]
    fn silence_classes_are_not_mechanisms() {
        for class in SILENCE_CLASSES {
            assert!(
                !is_catalogued(&format!("silence.{class}")),
                "silence.{class} must not be catalogued: a class is the investigation's input"
            );
        }
        assert!(
            !HALT_MECHANISMS.iter().any(|entry| entry.id.starts_with("silence.")),
            "the catalogue holds no `silence.` family"
        );
    }

    /// Lookup answers for a catalogued id and refuses anything else.
    #[test]
    #[serial_test::parallel(env)]
    fn lookup_is_the_closed_vocabulary() {
        assert_eq!(
            mechanism("prompt.password").map(|m| m.id),
            Some("prompt.password")
        );
        assert!(is_catalogued("behaviour.oscillation"));
        for bogus in [
            "",
            "prompt",
            "prompt.",
            ".password",
            "Prompt.Password",
            "prompt.unheard_of",
        ] {
            assert!(!is_catalogued(bogus), "{bogus:?} must not resolve");
        }
    }
}
