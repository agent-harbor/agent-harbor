// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M13: the two-machine acceptance gate.
//!
//! Every milestone above verifies its own seam. None of them verifies the
//! seams' composition, which is what this gate exists for: a scripted walk
//! across two real hosts, in the order a real user meets it.
//!
//! The rule that makes the gate worth having is that it runs on REAL
//! components. A mocked executor or a stubbed enrollment channel would let the
//! walk pass while proving nothing about the thing it claims to prove — and
//! would do so silently, because a mock that works is indistinguishable from
//! the real one until it matters. [`AcceptancePath`] therefore refuses to
//! describe a run that has one wired in.

use std::fmt;

/// One component the acceptance walk depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    /// What it is, e.g. `"executor"` or `"task-manager"`.
    pub role: &'static str,
    /// How it is provided.
    pub provenance: Provenance,
}

/// Where a component came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// The shipped binary, running for real.
    Real,
    /// A stand-in. Permitted for exactly one role — see [`AcceptancePath::validate`].
    Mock,
}

/// The only component the gate is allowed to mock.
///
/// The LLM, because a real one makes the walk non-deterministic and costs money
/// per run, and because nothing in Fleet Connect is about what the model says —
/// only about whether its output reaches the right terminal on the right
/// machine.
pub const MOCKABLE_ROLE: &str = "llm";

/// The components an acceptance run is built from.
#[derive(Clone, Debug, Default)]
pub struct AcceptancePath {
    pub components: Vec<Component>,
    /// Commands the walk invoked, for the manual-enrollment assertion below.
    pub invoked_commands: Vec<String>,
}

/// Why an acceptance path was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcceptanceViolation {
    /// A component that must be real was mocked.
    MockedComponent { role: &'static str },
    /// The walk enrolled a machine by hand (an unattended `ah login`).
    ///
    /// Enrollment must happen because the user signed in, not because the test
    /// asked for it. A walk that enrolls by hand proves the transport works
    /// while saying nothing about the feature, which is joining automatically.
    ManualEnrollment { command: String },
}

impl fmt::Display for AcceptanceViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MockedComponent { role } => write!(
                f,
                "the acceptance path has a mocked `{role}`. Only `{MOCKABLE_ROLE}` may be \
                 mocked: a stand-in anywhere else lets the walk pass while proving nothing \
                 about the composition it exists to test."
            ),
            Self::ManualEnrollment { command } => write!(
                f,
                "the acceptance walk ran `{command}`. Enrollment must happen because the user \
                 signed in, not because the test asked for it — otherwise the walk proves the \
                 transport works and says nothing about joining automatically."
            ),
        }
    }
}

impl AcceptancePath {
    /// Refuse a run that cannot prove what it claims.
    ///
    /// Called before the walk starts, so a misconfigured harness fails loudly
    /// at setup rather than producing a green result that means nothing.
    pub fn validate(&self) -> Result<(), Vec<AcceptanceViolation>> {
        let mut violations = Vec::new();

        for component in &self.components {
            if component.provenance == Provenance::Mock && component.role != MOCKABLE_ROLE {
                violations.push(AcceptanceViolation::MockedComponent {
                    role: component.role,
                });
            }
        }

        for command in &self.invoked_commands {
            if mentions_manual_enrollment(command) {
                violations.push(AcceptanceViolation::ManualEnrollment {
                    command: command.clone(),
                });
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

/// The `ah login` options that select its unattended (operator) form, which
/// enrolls a host by hand (CLI/login.md § Unattended enrollment and
/// enrollment management).
const UNATTENDED_LOGIN_OPTIONS: &[&str] = &[
    "--bootstrap-token",
    "--bootstrap-token-file",
    "--identity-provider",
    "--identity-spiffe-socket",
    "--identity-cert",
    "--identity-key",
    "--identity-vault-addr",
    "--identity-vault-mount",
    "--identity-vault-role",
    "--identity-vault-token",
    "--identity-exec-command",
    "--fleet-url",
    "--unless-enrolled",
    "--enrollment",
    "--default",
];

/// Whether a command enrolls a machine by hand.
///
/// That is the unattended form of `ah login` or `ah login share` (and the
/// retired `ah enroll` with an enrolling verb). Matched on the options and the
/// verb rather than the substring `login`, so signing in — the act under test —
/// and `ah login status` — a read-only query the walk legitimately makes to
/// observe what the daemon did — are not mistaken for enrolling.
fn mentions_manual_enrollment(command: &str) -> bool {
    let mut words = command.split_whitespace().skip_while(|w| *w != "enroll" && *w != "login");
    match words.next() {
        Some("login") => {
            let rest: Vec<&str> = words.collect();
            let unattended = rest.iter().any(|word| {
                let flag = word.split('=').next().unwrap_or(word);
                UNATTENDED_LOGIN_OPTIONS.contains(&flag)
            });
            unattended || rest.contains(&"share")
        }
        Some("enroll") => match words.next() {
            Some(verb) => matches!(verb, "install" | "add" | "create" | "share"),
            // A bare `ah enroll` with no verb was the interactive enroller.
            None => true,
        },
        _ => false,
    }
}
