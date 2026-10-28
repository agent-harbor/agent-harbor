// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a running agent session is moved to another account, per agent and
//! version: the measured strategy table of
//! `specs/3rd-Party-Agents/Credential-Switching.md` § Selected strategy
//! (ACS-AREQ1), and the plan the switch coordinator follows for it
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Sequence).
//!
//! The table is data: `agent-credential-switching/strategy.toml`, embedded
//! here and checked against the measurement records by
//! `just check-agent-credential-switch-coverage`, so an agent upgrade changes
//! the records and that file, never this code. A row says what the
//! measurements select; [`StrategyTable::lookup`] turns it into what Agent
//! Harbor does, which differs from the row in two ways:
//!
//! - **M1′ is not used.** Answering the pending request with a `401` after
//!   rewriting the login (Claude Code, grok) is the operator's open decision
//!   (Credential-Switching.md Q1). Until it is decided the selection falls to
//!   the next decision rule: M2 with substitution for the pending request
//!   where the next turn adopts the new login (Claude Code), else M6 (grok).
//!   [`PendingTurnPlan`] has no variant that sends a `401`, so no lookup can
//!   produce one.
//! - **An unmeasured agent or version is substituted (M6)**, as a session
//!   without a shim is today: nothing is known about how it re-reads its
//!   login, and substitution keeps every request served.
//!
//! The rows were measured with the agent reading its login from its native
//! file. A launch that hands the agent its login some other way changes
//! what a rewritten file does, so the launch looks its plan up with how it
//! delivers the login ([`StrategyTable::lookup_for_delivery`],
//! [`LoginDelivery`]): a login in the environment (OpenCode's
//! `OPENCODE_AUTH_CONTENT`, which a remote-mode launch uses) outranks the
//! file, measured for OpenCode 1.19.0 on 2026-10-27
//! (`specs/3rd-Party-Agents/Credential-Switching-Measurement.md` § Login
//! delivered in the environment), so such a launch is substituted and no
//! retryable answer is spent on a switch the agent cannot see.

use std::cmp::Ordering;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::types::AgentSoftware;

/// The embedded table (`agent-credential-switching/strategy.toml`).
const STRATEGY_TOML: &str = include_str!("../../../agent-credential-switching/strategy.toml");

/// The schema the table declares.
pub const STRATEGY_SCHEMA: &str = "ah-agent-credential-switching-strategy/v1";

/// Whether the operator approved M1′ (Credential-Switching.md Q1). Not
/// approved: no code path sends the `401` of M1′, and this constant only
/// records why a row that selects it is planned differently.
pub const M1_PRIME_APPROVED: bool = false;

/// A method of Credential-Switching.md § Methods, as a row names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SwitchMethod {
    /// Rewrite the native login, answer the pending request with a retryable
    /// non-credential error; the retry carries the new login.
    #[serde(rename = "M1")]
    NativeFileRetryable,
    /// Rewrite the native login, answer the pending request with a `401`
    /// (pending the operator's decision Q1; never planned).
    #[serde(rename = "M1'")]
    NativeFileCredentialError,
    /// Rewrite the native login; the pending request is substituted, the
    /// next turn carries the new login.
    #[serde(rename = "M2")]
    NativeFileNextTurn,
    /// A login through an interface of the running session.
    #[serde(rename = "M4")]
    Programmatic,
    /// Proxy-side substitution.
    #[serde(rename = "M6")]
    Substitution,
}

impl SwitchMethod {
    /// The method's name in the specification (`M1`, `M1'`, ...).
    pub fn spec_name(self) -> &'static str {
        match self {
            Self::NativeFileRetryable => "M1",
            Self::NativeFileCredentialError => "M1'",
            Self::NativeFileNextTurn => "M2",
            Self::Programmatic => "M4",
            Self::Substitution => "M6",
        }
    }
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyRow {
    /// The agent, as the measurement probe names it (`claude`, `codex`,
    /// `grok`, `agy`, `opencode`, `amp`, `cursor`, `gemini`, `goose`).
    pub agent: String,
    /// The first version of the range (inclusive).
    pub first: String,
    /// The last version of the range (inclusive).
    pub last: String,
    /// The measured selection for the request that met the switch.
    pub pending_turn: SwitchMethod,
    /// The measured selection for the session's next turn.
    pub next_turn: SwitchMethod,
    /// The agent's measured retryable non-credential status.
    pub retryable_status: u16,
    /// The agent spec section the row comes from.
    pub spec: String,
}

impl StrategyRow {
    /// Whether `version` lies in the row's range.
    pub fn covers(&self, version: &AgentVersion) -> bool {
        match (
            AgentVersion::parse(&self.first),
            AgentVersion::parse(&self.last),
        ) {
            (Some(first), Some(last)) => {
                version.cmp(&first) != Ordering::Less && version.cmp(&last) != Ordering::Greater
            }
            _ => false,
        }
    }
}

/// The table file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrategyFile {
    schema: String,
    measured: String,
    #[serde(default)]
    row: Vec<StrategyRow>,
}

/// Why the embedded table could not be used.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StrategyTableError {
    /// Not TOML of the expected shape.
    #[error("the credential-switching strategy table does not parse: {0}")]
    Parse(String),
    /// Another schema.
    #[error("the credential-switching strategy table has schema {0:?}, expected {STRATEGY_SCHEMA}")]
    Schema(String),
    /// A row names an agent the probe does not measure.
    #[error("the credential-switching strategy table names an unknown agent {0:?}")]
    UnknownAgent(String),
    /// A row's range does not parse, or is empty.
    #[error(
        "the credential-switching strategy row of {agent} has an invalid range {first}..{last}"
    )]
    Range {
        /// The row's agent.
        agent: String,
        /// The row's first version.
        first: String,
        /// The row's last version.
        last: String,
    },
    /// Two rows of one agent overlap.
    #[error("the credential-switching strategy rows of {0} overlap")]
    Overlap(String),
    /// A row's retryable status is not a retryable non-credential status
    /// (`429` or `5xx`): a `401` or `403` there would be M1's answer, the
    /// credential error of M1′ under another name.
    #[error(
        "the credential-switching strategy row of {agent} has retryable status {status}, \
         which is not 429 or 5xx"
    )]
    Status {
        /// The row's agent.
        agent: String,
        /// The row's status.
        status: u16,
    },
}

/// An agent version as the strategy compares it: the numeric dot-separated
/// components before the first `-` (`2026.09.10-fd3934a` is `2026.9.10`;
/// `0.0.1782120930-g64087b` is `0.0.1782120930`). Missing trailing
/// components count as zero.
#[derive(Debug, Clone)]
pub struct AgentVersion(Vec<u64>);

impl PartialEq for AgentVersion {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for AgentVersion {}

impl AgentVersion {
    /// Parse a version as an agent reports it. A leading `v` is accepted;
    /// anything else that is not a number makes it unparsable (`None`).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let core = text.split('-').next().unwrap_or_default();
        if core.is_empty() {
            return None;
        }
        core.split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
            .map(Self)
    }
}

impl Ord for AgentVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        let len = self.0.len().max(other.0.len());
        for index in 0..len {
            let left = self.0.get(index).copied().unwrap_or(0);
            let right = other.0.get(index).copied().unwrap_or(0);
            match left.cmp(&right) {
                Ordering::Equal => {}
                unequal => return unequal,
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for AgentVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The probe's name of `agent` (the table's `agent` key), for the agents the
/// probe measures; `None` for the others.
pub fn probe_agent_name(agent: AgentSoftware) -> Option<&'static str> {
    Some(match agent {
        AgentSoftware::Claude => "claude",
        AgentSoftware::Codex => "codex",
        AgentSoftware::Grok => "grok",
        AgentSoftware::AntiGravity => "agy",
        AgentSoftware::Opencode => "opencode",
        AgentSoftware::Amp => "amp",
        AgentSoftware::CursorCli => "cursor",
        AgentSoftware::Gemini => "gemini",
        AgentSoftware::Goose => "goose",
        _ => return None,
    })
}

/// How a launch hands the agent its login, which decides whether a
/// rewritten native login file can reach the agent at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginDelivery {
    /// The agent reads its login from its native login file: the delivery
    /// every row of the table was measured with.
    NativeFile,
    /// The agent is handed its login in its environment (OpenCode's
    /// `OPENCODE_AUTH_CONTENT`), which it reads in place of the file for the
    /// whole session: a rewritten file is not read. Measured for OpenCode
    /// 1.19.0 (2026-10-27: four retries after the rewrite, all on the login
    /// of the environment); assumed for every other agent and version, since
    /// no record measures otherwise.
    Environment,
}

/// What the coordinator does with the request that met the switch.
///
/// There is deliberately no variant for M1′ (a `401` to the agent): see the
/// module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTurnPlan {
    /// M1: have the shim write the new account's native login, then answer
    /// the request with `status` (the agent's retryable non-credential
    /// status) and no `Retry-After`; the agent's retry carries the new login.
    NativeFileRetryable {
        /// The status to answer with.
        status: u16,
    },
    /// M2: have the shim write the new account's native login and serve the
    /// request by substitution; the session's next turn carries the new
    /// login.
    NativeFileNextTurn,
    /// M6: serve the request (and the session) by substitution.
    Substitute,
}

/// Why a lookup planned what it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategySelection {
    /// The row's measured selection is used as it is.
    Measured,
    /// The row selects M1′, which awaits the operator's decision Q1; the
    /// next decision rule's method is used instead.
    AwaitingM1PrimeDecision,
    /// The agent is measured, but no row covers this version (or the version
    /// is unknown or unparsable): substitution.
    UnmeasuredVersion,
    /// The agent is not measured: substitution.
    UnmeasuredAgent,
    /// The launch hands the agent its login in its environment
    /// ([`LoginDelivery::Environment`]), which the agent prefers to a
    /// rewritten login file: substitution.
    LoginInEnvironment,
}

impl StrategySelection {
    /// A short, stable name for logs and events.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::AwaitingM1PrimeDecision => "m1_prime_awaiting_decision",
            Self::UnmeasuredVersion => "unmeasured_version",
            Self::UnmeasuredAgent => "unmeasured_agent",
            Self::LoginInEnvironment => "login_in_environment",
        }
    }
}

/// The strategy for one agent and version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedStrategy {
    /// The row that covers the version, when one does.
    pub row: Option<StrategyRow>,
    /// Why the plan is what it is.
    pub selection: StrategySelection,
    /// What happens to the request that met the switch.
    pub pending_turn: PendingTurnPlan,
    /// The method the session's next turn is switched by.
    pub next_turn: SwitchMethod,
}

impl SelectedStrategy {
    /// Whether the plan has the shim write the new account's native login
    /// (M1 or M2): only then does a session need a shim beside its agent.
    pub fn writes_native_login(&self) -> bool {
        self.pending_turn != PendingTurnPlan::Substitute
    }
}

/// The parsed table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyTable {
    measured: String,
    rows: Vec<StrategyRow>,
}

impl StrategyTable {
    /// The embedded table. A table that does not parse is a build defect
    /// the unit tests catch; at run time it degrades to an empty table, so
    /// every lookup substitutes (the behaviour without a shim).
    pub fn measured() -> &'static StrategyTable {
        static TABLE: OnceLock<StrategyTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            Self::parse(STRATEGY_TOML).unwrap_or_else(|error| {
                tracing::error!(%error, "credential switching falls back to substitution");
                StrategyTable {
                    measured: String::new(),
                    rows: Vec::new(),
                }
            })
        })
    }

    /// Parse a table in the file's format, checking its schema, its agents
    /// and that the ranges parse and do not overlap.
    pub fn parse(text: &str) -> Result<Self, StrategyTableError> {
        let file: StrategyFile =
            toml::from_str(text).map_err(|error| StrategyTableError::Parse(error.to_string()))?;
        if file.schema != STRATEGY_SCHEMA {
            return Err(StrategyTableError::Schema(file.schema));
        }
        let known = [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Grok,
            AgentSoftware::AntiGravity,
            AgentSoftware::Opencode,
            AgentSoftware::Amp,
            AgentSoftware::CursorCli,
            AgentSoftware::Gemini,
            AgentSoftware::Goose,
        ]
        .map(|agent| probe_agent_name(agent).unwrap_or_default());
        let mut ranges: Vec<(&str, AgentVersion, AgentVersion)> = Vec::new();
        for row in &file.row {
            if !known.contains(&row.agent.as_str()) {
                return Err(StrategyTableError::UnknownAgent(row.agent.clone()));
            }
            let invalid = || StrategyTableError::Range {
                agent: row.agent.clone(),
                first: row.first.clone(),
                last: row.last.clone(),
            };
            let first = AgentVersion::parse(&row.first).ok_or_else(invalid)?;
            let last = AgentVersion::parse(&row.last).ok_or_else(invalid)?;
            if first > last {
                return Err(invalid());
            }
            if !(row.retryable_status == 429 || (500..=599).contains(&row.retryable_status)) {
                return Err(StrategyTableError::Status {
                    agent: row.agent.clone(),
                    status: row.retryable_status,
                });
            }
            if ranges.iter().any(|(agent, other_first, other_last)| {
                *agent == row.agent && first <= *other_last && *other_first <= last
            }) {
                return Err(StrategyTableError::Overlap(row.agent.clone()));
            }
            ranges.push((row.agent.as_str(), first, last));
        }
        Ok(Self {
            measured: file.measured,
            rows: file.row,
        })
    }

    /// When the table's records were measured.
    pub fn measured_on(&self) -> &str {
        &self.measured
    }

    /// The rows, in the file's order.
    pub fn rows(&self) -> &[StrategyRow] {
        &self.rows
    }

    /// Whether some measured version of `agent` is switched by writing its
    /// native login (M1 or M2): a launch asks the agent its version only
    /// then.
    pub fn may_write_native_login(&self, agent: AgentSoftware) -> bool {
        let Some(name) = probe_agent_name(agent) else {
            return false;
        };
        self.rows
            .iter()
            .filter(|row| row.agent == name)
            .any(|row| plan_for_row(row).writes_native_login())
    }

    /// [`StrategyTable::lookup`] for a launch that hands the agent its login
    /// by `delivery`. Every row was measured with the native file; a login
    /// in the environment outranks a rewritten file
    /// ([`LoginDelivery::Environment`]), so a plan that writes the file is
    /// substituted instead ([`StrategySelection::LoginInEnvironment`]).
    pub fn lookup_for_delivery(
        &self,
        agent: AgentSoftware,
        version: Option<&str>,
        delivery: LoginDelivery,
    ) -> SelectedStrategy {
        let selected = self.lookup(agent, version);
        if delivery == LoginDelivery::Environment && selected.writes_native_login() {
            return SelectedStrategy {
                selection: StrategySelection::LoginInEnvironment,
                pending_turn: PendingTurnPlan::Substitute,
                next_turn: SwitchMethod::Substitution,
                ..selected
            };
        }
        selected
    }

    /// The strategy for `agent` at `version` (the version the running agent
    /// reports; `None` when the launch does not know it), for an agent that
    /// reads its login from its native file.
    pub fn lookup(&self, agent: AgentSoftware, version: Option<&str>) -> SelectedStrategy {
        let substitute = |selection| SelectedStrategy {
            row: None,
            selection,
            pending_turn: PendingTurnPlan::Substitute,
            next_turn: SwitchMethod::Substitution,
        };
        let Some(name) = probe_agent_name(agent) else {
            return substitute(StrategySelection::UnmeasuredAgent);
        };
        if !self.rows.iter().any(|row| row.agent == name) {
            return substitute(StrategySelection::UnmeasuredAgent);
        }
        let Some(version) = version.and_then(AgentVersion::parse) else {
            return substitute(StrategySelection::UnmeasuredVersion);
        };
        let Some(row) = self.rows.iter().find(|row| row.agent == name && row.covers(&version))
        else {
            return substitute(StrategySelection::UnmeasuredVersion);
        };
        plan_for_row(row)
    }
}

/// The plan for a measured row, applying decision Q1's absence to M1′.
fn plan_for_row(row: &StrategyRow) -> SelectedStrategy {
    let planned = |selection, pending_turn, next_turn| SelectedStrategy {
        row: Some(row.clone()),
        selection,
        pending_turn,
        next_turn,
    };
    match row.pending_turn {
        SwitchMethod::NativeFileRetryable => planned(
            StrategySelection::Measured,
            PendingTurnPlan::NativeFileRetryable {
                status: row.retryable_status,
            },
            row.next_turn,
        ),
        SwitchMethod::NativeFileNextTurn => planned(
            StrategySelection::Measured,
            PendingTurnPlan::NativeFileNextTurn,
            row.next_turn,
        ),
        SwitchMethod::Programmatic | SwitchMethod::Substitution => planned(
            StrategySelection::Measured,
            PendingTurnPlan::Substitute,
            SwitchMethod::Substitution,
        ),
        // Decision rule 2 selected M1′, whose use awaits the operator
        // (Credential-Switching.md Q1). Rule 3 applies where the next turn
        // adopts a rewritten login (M2, the pending request substituted);
        // rule 4 (M6) otherwise. `M1_PRIME_APPROVED` is false, and even an
        // approval would need a plan variant that sends the `401`, which
        // does not exist.
        SwitchMethod::NativeFileCredentialError => {
            const { assert!(!M1_PRIME_APPROVED) };
            if row.next_turn == SwitchMethod::NativeFileNextTurn {
                planned(
                    StrategySelection::AwaitingM1PrimeDecision,
                    PendingTurnPlan::NativeFileNextTurn,
                    SwitchMethod::NativeFileNextTurn,
                )
            } else {
                planned(
                    StrategySelection::AwaitingM1PrimeDecision,
                    PendingTurnPlan::Substitute,
                    SwitchMethod::Substitution,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> &'static StrategyTable {
        StrategyTable::measured()
    }

    #[test]
    fn the_embedded_table_parses_and_covers_every_measured_agent() {
        let parsed = StrategyTable::parse(STRATEGY_TOML).expect("the embedded table parses");
        assert_eq!(&parsed, table());
        assert_eq!(table().measured_on(), "2026-10-26");
        for agent in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Grok,
            AgentSoftware::AntiGravity,
            AgentSoftware::Opencode,
            AgentSoftware::Amp,
            AgentSoftware::CursorCli,
            AgentSoftware::Gemini,
            AgentSoftware::Goose,
        ] {
            let name = probe_agent_name(agent).expect("measured agent");
            assert!(
                table().rows().iter().any(|row| row.agent == name),
                "{name} has no row"
            );
        }
    }

    #[test]
    fn versions_compare_by_their_numeric_components() {
        let v = |text| AgentVersion::parse(text).expect(text);
        assert!(v("1.18.12") < v("1.19.0"));
        assert!(v("1.14.31") < v("1.18.12"));
        assert!(v("2.1.300") > v("2.1.286"));
        assert_eq!(v("1.19"), v("1.19.0"));
        assert_eq!(v("v1.19.0"), v("1.19.0"));
        assert_eq!(v("2026.09.10-fd3934a"), v("2026.9.10"));
        assert!(v("0.0.1792022479-ge66e24") > v("0.0.1782120930"));
        assert_eq!(AgentVersion::parse(""), None);
        assert_eq!(AgentVersion::parse("latest"), None);
        assert_eq!(AgentVersion::parse("1.x.0"), None);
    }

    #[test]
    fn opencode_and_goose_in_range_are_m1_with_503() {
        for (agent, version) in [
            (AgentSoftware::Opencode, "1.14.31"),
            (AgentSoftware::Opencode, "1.18.20"),
            (AgentSoftware::Opencode, "1.19.0"),
            (AgentSoftware::Goose, "1.46.0"),
            (AgentSoftware::Goose, "1.50.1"),
            (AgentSoftware::Goose, "1.52.0"),
        ] {
            let selected = table().lookup(agent, Some(version));
            assert_eq!(
                selected.selection,
                StrategySelection::Measured,
                "{agent:?} {version}"
            );
            assert_eq!(
                selected.pending_turn,
                PendingTurnPlan::NativeFileRetryable { status: 503 },
                "{agent:?} {version}"
            );
            assert_eq!(selected.next_turn, SwitchMethod::NativeFileRetryable);
        }
    }

    #[test]
    fn substitution_agents_in_range_are_m6() {
        for (agent, version) in [
            (AgentSoftware::Codex, "0.150.0"),
            (AgentSoftware::Codex, "0.162.1"),
            (AgentSoftware::Gemini, "0.40.1"),
            (AgentSoftware::Gemini, "0.64.0"),
            (AgentSoftware::AntiGravity, "1.4.5"),
            (AgentSoftware::CursorCli, "2026.09.28-64d2043"),
            (AgentSoftware::Amp, "0.0.1790820109-g3273db"),
        ] {
            let selected = table().lookup(agent, Some(version));
            assert_eq!(
                selected.selection,
                StrategySelection::Measured,
                "{agent:?} {version}"
            );
            assert_eq!(selected.pending_turn, PendingTurnPlan::Substitute);
            assert_eq!(selected.next_turn, SwitchMethod::Substitution);
        }
    }

    /// Claude Code and grok are measured as M1′; with decision Q1 open they
    /// get the next rule's method and never a plan that sends a `401`.
    #[test]
    fn claude_code_and_grok_never_get_m1_prime() {
        const { assert!(!M1_PRIME_APPROVED) };
        let claude = table().lookup(AgentSoftware::Claude, Some("2.1.272"));
        assert_eq!(
            claude.row.as_ref().map(|row| row.pending_turn),
            Some(SwitchMethod::NativeFileCredentialError),
            "the row records the measured selection"
        );
        assert_eq!(claude.selection, StrategySelection::AwaitingM1PrimeDecision);
        assert_eq!(claude.pending_turn, PendingTurnPlan::NativeFileNextTurn);
        assert_eq!(claude.next_turn, SwitchMethod::NativeFileNextTurn);

        let grok = table().lookup(AgentSoftware::Grok, Some("1.0.52"));
        assert_eq!(grok.selection, StrategySelection::AwaitingM1PrimeDecision);
        assert_eq!(grok.pending_turn, PendingTurnPlan::Substitute);
        assert_eq!(grok.next_turn, SwitchMethod::Substitution);

        // Whatever version (measured or not), the plan is never a 401: a
        // retryable plan's status is never 401 for these agents, and the
        // next turn is never M1′.
        for agent in [AgentSoftware::Claude, AgentSoftware::Grok] {
            for version in [
                None,
                Some("0.0.1"),
                Some("1.0.44"),
                Some("2.1.140"),
                Some("2.1.300"),
                Some("9.9.9"),
            ] {
                let selected = table().lookup(agent, version);
                assert!(
                    !matches!(
                        selected.pending_turn,
                        PendingTurnPlan::NativeFileRetryable { .. }
                    ),
                    "{agent:?} {version:?}: {selected:?}"
                );
                assert_ne!(selected.next_turn, SwitchMethod::NativeFileCredentialError);
            }
        }
    }

    #[test]
    fn an_out_of_range_or_unknown_version_falls_back_to_substitution() {
        for (agent, version) in [
            (AgentSoftware::Opencode, Some("1.14.30")),
            (AgentSoftware::Opencode, Some("1.19.1")),
            (AgentSoftware::Goose, Some("1.45.9")),
            (AgentSoftware::Goose, Some("2.0.0")),
            (AgentSoftware::Goose, None),
            (AgentSoftware::Opencode, Some("nightly")),
        ] {
            let selected = table().lookup(agent, version);
            assert_eq!(
                selected.selection,
                StrategySelection::UnmeasuredVersion,
                "{version:?}"
            );
            assert_eq!(selected.pending_turn, PendingTurnPlan::Substitute);
            assert_eq!(selected.next_turn, SwitchMethod::Substitution);
            assert_eq!(selected.row, None);
        }
    }

    #[test]
    fn an_unmeasured_agent_falls_back_to_substitution() {
        for agent in [
            AgentSoftware::Qwen,
            AgentSoftware::Copilot,
            AgentSoftware::Cursor,
            AgentSoftware::Muse,
            AgentSoftware::Acp,
        ] {
            let selected = table().lookup(agent, Some("1.0.0"));
            assert_eq!(
                selected.selection,
                StrategySelection::UnmeasuredAgent,
                "{agent:?}"
            );
            assert_eq!(selected.pending_turn, PendingTurnPlan::Substitute);
        }
    }

    /// Q4 of Credential-Switching-Shim.md, measured 2026-10-27: OpenCode
    /// 1.19.0 handed its login in `OPENCODE_AUTH_CONTENT` keeps it through
    /// every retry after `auth.json` is rewritten, so a remote-mode OpenCode
    /// launch (which hands it that way) is substituted, and no `503` is
    /// spent on a switch it cannot see. The native-file delivery keeps M1,
    /// and a plan that writes nothing is unchanged by the delivery.
    #[test]
    fn a_login_in_the_environment_is_substituted() {
        let env = table().lookup_for_delivery(
            AgentSoftware::Opencode,
            Some("1.19.0"),
            LoginDelivery::Environment,
        );
        assert_eq!(env.selection, StrategySelection::LoginInEnvironment);
        assert_eq!(env.pending_turn, PendingTurnPlan::Substitute);
        assert_eq!(env.next_turn, SwitchMethod::Substitution);
        assert!(!env.writes_native_login());
        assert_eq!(env.selection.as_str(), "login_in_environment");
        assert_eq!(
            env.row.as_ref().map(|row| row.agent.as_str()),
            Some("opencode"),
            "the measured row is still named"
        );
        let file = table().lookup_for_delivery(
            AgentSoftware::Opencode,
            Some("1.19.0"),
            LoginDelivery::NativeFile,
        );
        assert_eq!(
            file,
            table().lookup(AgentSoftware::Opencode, Some("1.19.0"))
        );
        assert_eq!(
            file.pending_turn,
            PendingTurnPlan::NativeFileRetryable { status: 503 }
        );
        assert!(file.writes_native_login());
        // Goose reads its login from its file: M1 either way it is asked.
        let goose = table().lookup_for_delivery(
            AgentSoftware::Goose,
            Some("1.50.1"),
            LoginDelivery::NativeFile,
        );
        assert_eq!(
            goose.pending_turn,
            PendingTurnPlan::NativeFileRetryable { status: 503 }
        );
        // A substituted plan stays as it was.
        for delivery in [LoginDelivery::NativeFile, LoginDelivery::Environment] {
            let codex =
                table().lookup_for_delivery(AgentSoftware::Codex, Some("0.162.1"), delivery);
            assert_eq!(codex.selection, StrategySelection::Measured);
            assert_eq!(codex.pending_turn, PendingTurnPlan::Substitute);
        }
    }

    #[test]
    fn only_agents_with_a_native_login_plan_are_asked_their_version() {
        assert!(table().may_write_native_login(AgentSoftware::Opencode));
        assert!(table().may_write_native_login(AgentSoftware::Goose));
        // M2 (substitution until its writer exists, but a native-login plan).
        assert!(table().may_write_native_login(AgentSoftware::Claude));
        for agent in [
            AgentSoftware::Grok,
            AgentSoftware::Codex,
            AgentSoftware::Gemini,
            AgentSoftware::AntiGravity,
            AgentSoftware::CursorCli,
            AgentSoftware::Amp,
            AgentSoftware::Qwen,
        ] {
            assert!(!table().may_write_native_login(agent), "{agent:?}");
        }
    }

    #[test]
    fn a_malformed_table_is_refused() {
        let head = format!("schema = \"{STRATEGY_SCHEMA}\"\nmeasured = \"2026-10-26\"\n");
        let row = |agent: &str, first: &str, last: &str| {
            format!(
                "[[row]]\nagent = \"{agent}\"\nfirst = \"{first}\"\nlast = \"{last}\"\n\
                 pending_turn = \"M1\"\nnext_turn = \"M1\"\nretryable_status = 503\nspec = \"x\"\n"
            )
        };
        assert!(matches!(
            StrategyTable::parse("schema = \"other/v1\"\nmeasured = \"x\"\n"),
            Err(StrategyTableError::Schema(_))
        ));
        assert!(matches!(
            StrategyTable::parse(&format!("{head}{}", row("qwen", "1.0.0", "1.0.1"))),
            Err(StrategyTableError::UnknownAgent(_))
        ));
        assert!(matches!(
            StrategyTable::parse(&format!("{head}{}", row("goose", "1.2.0", "1.1.0"))),
            Err(StrategyTableError::Range { .. })
        ));
        assert!(matches!(
            StrategyTable::parse(&format!(
                "{head}{}{}",
                row("goose", "1.0.0", "1.5.0"),
                row("goose", "1.5.0", "1.6.0")
            )),
            Err(StrategyTableError::Overlap(_))
        ));
        assert!(matches!(
            StrategyTable::parse(
                &format!("{head}{}", row("goose", "1.0.0", "1.5.0"))
                    .replace("\"M1\"\nnext", "\"M7\"\nnext")
            ),
            Err(StrategyTableError::Parse(_))
        ));
        // A credential status as the "retryable" answer would be M1′ under
        // M1's name: refused, as is anything that is not 429 or 5xx.
        for status in ["401", "403", "200", "499", "600"] {
            assert_eq!(
                StrategyTable::parse(
                    &format!("{head}{}", row("goose", "1.0.0", "1.5.0")).replace(
                        "retryable_status = 503",
                        &format!("retryable_status = {status}")
                    )
                ),
                Err(StrategyTableError::Status {
                    agent: "goose".to_string(),
                    status: status.parse().expect("status"),
                }),
                "{status}"
            );
        }
        let ok = StrategyTable::parse(&format!(
            "{head}{}{}",
            row("goose", "1.0.0", "1.5.0"),
            row("goose", "1.5.1", "1.6.0")
        ))
        .expect("adjacent rows");
        assert_eq!(ok.rows().len(), 2);
    }
}
