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
//! Harbor does:
//!
//! - **M1′** (Claude Code, grok): rewrite the login, then answer the pending
//!   request with the row's `credential_status` (`401`), approved by the
//!   operator on 2026-10-28 (Credential-Switching.md Q1, "Approve M1′").
//!   [`PendingTurnPlan::NativeFileCredentialError`] is the only plan that
//!   carries a credential status, and the table refuses one on any row that
//!   does not select M1′; the coordinator sends it only after the shim's
//!   `switched` acknowledgement (Credential-Switching-Shim.md § Sequence).
//! - **An unmeasured agent or version is substituted (M6)**, as a session
//!   without a shim is today: nothing is known about how it re-reads its
//!   login, and substitution keeps every request served. This matters most
//!   for M1′: a version that is not measured to re-read its login on a `401`
//!   would refresh the old one instead.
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

/// The only credential status a row may carry ([`StrategyRow::credential_status`]):
/// the `401` the M1′ rows were measured with (the probe's `--fault-status
/// 401`, `scripts/probe_agent_credential_switch.py`).
pub const M1_PRIME_STATUS: u16 = 401;

/// A method of Credential-Switching.md § Methods, as a row names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SwitchMethod {
    /// Rewrite the native login, answer the pending request with a retryable
    /// non-credential error; the retry carries the new login.
    #[serde(rename = "M1")]
    NativeFileRetryable,
    /// Rewrite the native login, answer the pending request with a `401`
    /// once the shim acknowledged the rewrite (decision Q1, 2026-10-28).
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
    /// The credential status M1′ answers with: present exactly on the rows
    /// that select M1′, and always [`M1_PRIME_STATUS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_status: Option<u16>,
    /// The agent spec section the row comes from.
    pub spec: String,
    /// The record that allows the proxy to intervene on this range's auth
    /// headers (ACS-AREQ1 rules 2 and 3); `None`: no study or blessing is
    /// recorded (`[credentials.interventions] substitution = "recorded"`
    /// then substitutes nothing for the range).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervention: Option<Intervention>,
}

/// A recorded permission for the proxy to intervene on an agent version's
/// auth headers (`specs/3rd-Party-Agents/Credential-Switching.md`,
/// ACS-AREQ1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intervention {
    /// Which rule allows it: a source study (open-source agents, rule 2) or
    /// a blessing (closed-source agents, rule 3).
    pub kind: InterventionKind,
    /// The repository path of the study, or of the captured requests and
    /// their independent review (decision Q5).
    pub record: String,
}

/// [`Intervention::kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InterventionKind {
    /// ACS-AREQ1 rule 2.
    SourceStudy,
    /// ACS-AREQ1 rule 3.
    Blessing,
}

/// Whether the agent the probe names `agent` is open source: its
/// interventions are source studies, a closed-source agent's are blessings.
pub fn is_open_source_agent(agent: &str) -> bool {
    matches!(agent, "codex" | "gemini" | "opencode" | "goose")
}

impl StrategyRow {
    /// Whether either column of the row selects M1′.
    pub fn selects_m1_prime(&self) -> bool {
        self.pending_turn == SwitchMethod::NativeFileCredentialError
            || self.next_turn == SwitchMethod::NativeFileCredentialError
    }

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
    /// A row's credential status is missing on an M1′ row, present on
    /// another row, or not [`M1_PRIME_STATUS`]: only M1′ answers with a
    /// credential error, and only with the `401` it was measured with.
    #[error(
        "the credential-switching strategy row of {agent} has credential status {status:?}; \
         a row that selects M1' needs 401 and no other row may have one"
    )]
    CredentialStatus {
        /// The row's agent.
        agent: String,
        /// The row's credential status.
        status: Option<u16>,
    },
    /// A row's intervention is of the other kind than the agent's licence
    /// allows (a blessing for an open-source agent, a source study for a
    /// closed-source one), or names no record.
    #[error(
        "the credential-switching strategy row of {agent} records a {kind:?} intervention; \
         an open-source agent's is a source-study and a closed-source agent's a blessing, \
         each with a record"
    )]
    Intervention {
        /// The row's agent.
        agent: String,
        /// The recorded kind.
        kind: InterventionKind,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTurnPlan {
    /// M1: have the shim write the new account's native login, then answer
    /// the request with `status` (the agent's retryable non-credential
    /// status) and no `Retry-After`; the agent's retry carries the new login.
    NativeFileRetryable {
        /// The status to answer with.
        status: u16,
    },
    /// M1′ (decision Q1, 2026-10-28): have the shim write the new account's
    /// native login and, **only once the shim acknowledged it**, answer the
    /// request with `status` (the credential error, `401`); the agent's
    /// credential recovery re-reads the login and retries with it. Without
    /// the acknowledgement the request is substituted and the credential
    /// error is never sent: the agent would refresh its old login instead.
    NativeFileCredentialError {
        /// The status to answer with ([`M1_PRIME_STATUS`]).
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
    /// (M1, M1′ or M2): only then does a session need a shim beside its
    /// agent.
    pub fn writes_native_login(&self) -> bool {
        self.pending_turn != PendingTurnPlan::Substitute
    }

    /// Whether the plan answers the pending request with a credential error
    /// (M1′).
    pub fn answers_with_credential_error(&self) -> bool {
        matches!(
            self.pending_turn,
            PendingTurnPlan::NativeFileCredentialError { .. }
        )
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
            // A credential status only where M1′ is selected, and only the
            // measured `401`: no other row can make the coordinator send a
            // credential error.
            let expected = row.selects_m1_prime().then_some(M1_PRIME_STATUS);
            if row.credential_status != expected {
                return Err(StrategyTableError::CredentialStatus {
                    agent: row.agent.clone(),
                    status: row.credential_status,
                });
            }
            if let Some(intervention) = &row.intervention {
                let expected = if is_open_source_agent(&row.agent) {
                    InterventionKind::SourceStudy
                } else {
                    InterventionKind::Blessing
                };
                if intervention.kind != expected || intervention.record.trim().is_empty() {
                    return Err(StrategyTableError::Intervention {
                        agent: row.agent.clone(),
                        kind: intervention.kind,
                    });
                }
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
    /// native login (M1, M1′ or M2): a launch asks the agent its version
    /// only then.
    pub fn may_write_native_login(&self, agent: AgentSoftware) -> bool {
        let Some(name) = probe_agent_name(agent) else {
            return false;
        };
        self.rows
            .iter()
            .filter(|row| row.agent == name)
            .any(|row| plan_for_row(row).writes_native_login())
    }

    /// The recorded intervention for `agent` at `version` (the version its
    /// credential shim reported; `None` when unknown, which records none).
    pub fn intervention(
        &self,
        agent: AgentSoftware,
        version: Option<&str>,
    ) -> Option<&Intervention> {
        let name = probe_agent_name(agent)?;
        let version = version.and_then(AgentVersion::parse)?;
        self.rows
            .iter()
            .find(|row| row.agent == name && row.covers(&version))?
            .intervention
            .as_ref()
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

/// The plan for a measured row.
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
        // Decision rule 2 selected M1′, approved by the operator on
        // 2026-10-28 (Credential-Switching.md Q1). The table guarantees the
        // row's credential status is the measured `401`; a row without one
        // cannot be parsed, and is substituted here all the same.
        SwitchMethod::NativeFileCredentialError => match row.credential_status {
            Some(status) => planned(
                StrategySelection::Measured,
                PendingTurnPlan::NativeFileCredentialError { status },
                row.next_turn,
            ),
            None => planned(
                StrategySelection::Measured,
                PendingTurnPlan::Substitute,
                SwitchMethod::Substitution,
            ),
        },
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

    /// Decision Q1 (2026-10-28, "Approve M1′"): Claude Code and grok, in
    /// their measured version ranges, are switched by M1′, answering the
    /// pending request with the measured `401` (Claude Code then M2 from the
    /// next turn, grok M1′ again). Outside those ranges, or with an unknown
    /// version, they are substituted and never get a credential error.
    #[test]
    fn claude_code_and_grok_get_m1_prime_only_in_their_measured_ranges() {
        for (agent, version, next) in [
            (
                AgentSoftware::Claude,
                "2.1.140",
                SwitchMethod::NativeFileNextTurn,
            ),
            (
                AgentSoftware::Claude,
                "2.1.272",
                SwitchMethod::NativeFileNextTurn,
            ),
            (
                AgentSoftware::Claude,
                "2.1.300",
                SwitchMethod::NativeFileNextTurn,
            ),
            (
                AgentSoftware::Claude,
                "2.1.316",
                SwitchMethod::NativeFileNextTurn,
            ),
            (
                AgentSoftware::Claude,
                "2.1.322",
                SwitchMethod::NativeFileNextTurn,
            ),
            (
                AgentSoftware::Grok,
                "0.2.82",
                SwitchMethod::NativeFileCredentialError,
            ),
            (
                AgentSoftware::Grok,
                "1.0.46",
                SwitchMethod::NativeFileCredentialError,
            ),
            (
                AgentSoftware::Grok,
                "1.0.52",
                SwitchMethod::NativeFileCredentialError,
            ),
        ] {
            let selected = table().lookup(agent, Some(version));
            assert_eq!(
                selected.selection,
                StrategySelection::Measured,
                "{agent:?} {version}"
            );
            assert_eq!(
                selected.pending_turn,
                PendingTurnPlan::NativeFileCredentialError { status: 401 },
                "{agent:?} {version}"
            );
            assert!(selected.writes_native_login());
            assert!(selected.answers_with_credential_error());
            assert_eq!(selected.next_turn, next, "{agent:?} {version}");
            assert_eq!(
                selected.row.as_ref().and_then(|row| row.credential_status),
                Some(M1_PRIME_STATUS)
            );
        }
        for (agent, version) in [
            (AgentSoftware::Claude, None),
            (AgentSoftware::Claude, Some("2.1.139")),
            (AgentSoftware::Claude, Some("2.1.323")),
            (AgentSoftware::Claude, Some("2.2.0")),
            (AgentSoftware::Grok, Some("0.2.81")),
            (AgentSoftware::Grok, Some("1.0.53")),
            (AgentSoftware::Grok, Some("1.0.70")),
            (AgentSoftware::Grok, Some("nightly")),
        ] {
            let selected = table().lookup(agent, version);
            assert_eq!(
                selected.selection,
                StrategySelection::UnmeasuredVersion,
                "{agent:?} {version:?}"
            );
            assert_eq!(selected.pending_turn, PendingTurnPlan::Substitute);
            assert!(!selected.answers_with_credential_error());
        }
        // A login in the environment would outrank the rewritten file: no
        // credential error is spent on it.
        let env = table().lookup_for_delivery(
            AgentSoftware::Grok,
            Some("1.0.52"),
            LoginDelivery::Environment,
        );
        assert_eq!(env.pending_turn, PendingTurnPlan::Substitute);
    }

    /// Only the M1′ rows can plan a credential error: every other measured
    /// agent and version is answered with a retryable status or substituted.
    #[test]
    fn no_other_agent_is_planned_a_credential_error() {
        for row in table().rows() {
            let selected = plan_for_row(row);
            assert_eq!(
                selected.answers_with_credential_error(),
                row.selects_m1_prime()
                    && row.pending_turn == SwitchMethod::NativeFileCredentialError,
                "{row:?}"
            );
            if let PendingTurnPlan::NativeFileRetryable { status } = selected.pending_turn {
                assert!(status == 429 || (500..=599).contains(&status), "{row:?}");
            }
            assert_eq!(
                row.credential_status.is_some(),
                row.selects_m1_prime(),
                "{row:?}"
            );
        }
        let m1_prime: Vec<&str> = table()
            .rows()
            .iter()
            .filter(|row| row.selects_m1_prime())
            .map(|row| row.agent.as_str())
            .collect();
        assert_eq!(m1_prime, ["claude", "grok"]);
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
            AgentSoftware::Zcode,
            AgentSoftware::MinimaxCode,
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
        // M1′ (decision Q1).
        assert!(table().may_write_native_login(AgentSoftware::Claude));
        assert!(table().may_write_native_login(AgentSoftware::Grok));
        for agent in [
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

    /// ACS-AREQ1 rules 2 and 3: an open-source agent's row may record a
    /// source study, a closed-source agent's a blessing, each with its
    /// record; the other kind, or an empty record, is refused. The lookup
    /// finds a range's intervention only for a known version inside it.
    #[test]
    fn an_intervention_is_a_source_study_for_open_source_agents_and_a_blessing_otherwise() {
        let head = format!("schema = \"{STRATEGY_SCHEMA}\"\nmeasured = \"2026-11-03\"\n");
        let row = |agent: &str, kind: &str, record: &str| {
            format!(
                "[[row]]\nagent = \"{agent}\"\nfirst = \"1.0.0\"\nlast = \"1.5.0\"\n\
                 pending_turn = \"M6\"\nnext_turn = \"M6\"\nretryable_status = 503\nspec = \"x\"\n\
                 intervention = {{ kind = \"{kind}\", record = \"{record}\" }}\n"
            )
        };
        let table = StrategyTable::parse(&format!(
            "{head}{}{}",
            row(
                "goose",
                "source-study",
                "agent-credential-switching/studies/goose-1.md"
            ),
            row(
                "amp",
                "blessing",
                "agent-credential-switching/blessings/amp-1.md"
            )
        ))
        .expect("matching kinds parse");
        assert_eq!(
            table.intervention(AgentSoftware::Goose, Some("1.2.0")).map(|i| i.kind),
            Some(InterventionKind::SourceStudy)
        );
        assert_eq!(
            table.intervention(AgentSoftware::Amp, Some("1.5.0")).map(|i| i.kind),
            Some(InterventionKind::Blessing)
        );
        assert_eq!(
            table.intervention(AgentSoftware::Goose, Some("1.6.0")),
            None,
            "outside"
        );
        assert_eq!(
            table.intervention(AgentSoftware::Goose, None),
            None,
            "unknown version"
        );
        assert_eq!(
            table.intervention(AgentSoftware::Codex, Some("1.2.0")),
            None,
            "no row"
        );
        for (agent, kind, record) in [
            ("goose", "blessing", "x.md"),
            ("amp", "source-study", "x.md"),
            ("amp", "blessing", " "),
        ] {
            assert!(
                matches!(
                    StrategyTable::parse(&format!("{head}{}", row(agent, kind, record))),
                    Err(StrategyTableError::Intervention { .. })
                ),
                "{agent} {kind} {record:?}"
            );
        }
    }

    /// A `401` is allowed only as an M1′ row's credential status, never as a
    /// retryable status, and an M1′ row must have exactly that status.
    #[test]
    fn only_an_m1_prime_row_may_carry_the_401() {
        let head = format!("schema = \"{STRATEGY_SCHEMA}\"\nmeasured = \"2026-10-26\"\n");
        let row = |pending: &str, next: &str, retryable: u16, credential: Option<u16>| {
            let credential = credential
                .map(|status| format!("credential_status = {status}\n"))
                .unwrap_or_default();
            format!(
                "{head}[[row]]\nagent = \"grok\"\nfirst = \"1.0.0\"\nlast = \"1.0.52\"\n\
                 pending_turn = \"{pending}\"\nnext_turn = \"{next}\"\n\
                 retryable_status = {retryable}\n{credential}spec = \"x\"\n"
            )
        };
        let refused = |status| {
            Err(StrategyTableError::CredentialStatus {
                agent: "grok".to_string(),
                status,
            })
        };
        // Accepted: M1′ in either column, with the 401.
        for (pending, next) in [("M1'", "M1'"), ("M1'", "M2"), ("M6", "M1'")] {
            let parsed = StrategyTable::parse(&row(pending, next, 503, Some(401)))
                .unwrap_or_else(|error| panic!("{pending}/{next}: {error}"));
            assert_eq!(parsed.rows()[0].credential_status, Some(401));
        }
        // An M1′ row without its credential status, or with another one.
        assert_eq!(
            StrategyTable::parse(&row("M1'", "M1'", 503, None)),
            refused(None)
        );
        for status in [403, 429, 503, 200] {
            assert_eq!(
                StrategyTable::parse(&row("M1'", "M1'", 503, Some(status))),
                refused(Some(status)),
                "{status}"
            );
        }
        // Any other row with a credential status, the 401 included.
        for (pending, next) in [("M1", "M1"), ("M2", "M2"), ("M6", "M6"), ("M4", "M6")] {
            assert_eq!(
                StrategyTable::parse(&row(pending, next, 503, Some(401))),
                refused(Some(401)),
                "{pending}/{next}"
            );
        }
        // The 401 is never a retryable status, M1′ row or not.
        for (pending, next, credential) in [("M1'", "M1'", Some(401)), ("M1", "M1", None)] {
            assert_eq!(
                StrategyTable::parse(&row(pending, next, 401, credential)),
                Err(StrategyTableError::Status {
                    agent: "grok".to_string(),
                    status: 401,
                }),
                "{pending}"
            );
        }
    }
}
