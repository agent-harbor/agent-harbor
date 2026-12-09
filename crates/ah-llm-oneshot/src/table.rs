// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-agent one-shot table, `ah-lib://agent-config/one-shot.toml`
//! (specs/One-Shot-LLM-Calls.md § The per-agent table): how each agent is
//! launched for a one-shot call, keyed by the agent's version.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The table's path in ah-lib.
pub const ONE_SHOT_TABLE_ASSET: &str = "agent-config/one-shot.toml";

/// How the answer is read from the agent's standard output
/// ([`crate::answer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum OutputFormat {
    /// One JSON object: `result`, `structured_output`, `usage`, `modelUsage`.
    #[serde(rename = "claude-json")]
    ClaudeJson,
    /// One JSON event per line; the answer is the last `agent_message`.
    #[serde(rename = "codex-jsonl")]
    CodexJsonl,
    /// One JSON object: `response`, `stats.models`.
    #[serde(rename = "gemini-json")]
    GeminiJson,
    /// One JSON object: `status`, `response`, `usage`.
    #[serde(rename = "agy-json")]
    AgyJson,
}

/// How the schema option takes the schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchemaForm {
    /// The schema's JSON text as the option's value.
    Inline,
    /// A path to a file holding the schema.
    File,
}

/// One row: one agent, from one version on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OneShotRow {
    /// The agent's `ah` launcher name.
    pub agent: String,
    /// The first version the row was checked against.
    pub min_version: String,
    #[serde(default)]
    pub answer_args: Vec<String>,
    #[serde(default)]
    pub schema_option: Option<String>,
    #[serde(default)]
    pub schema_form: Option<SchemaForm>,
    #[serde(default)]
    pub tools_off_args: Vec<String>,
    #[serde(default)]
    pub approval_mode: Option<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub output: OutputFormat,
    /// The multi-turn non-interactive mode for a warm session, if the agent
    /// has one ([`crate::warm`]).
    #[serde(default)]
    pub warm_args: Vec<String>,
    /// The message that starts a fresh thread in a warm session, sent before
    /// every question after the first.
    #[serde(default)]
    pub fresh_thread: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TableFile {
    #[serde(default)]
    agent: Vec<OneShotRow>,
}

/// The parsed table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShotTable {
    rows: Vec<OneShotRow>,
}

impl OneShotTable {
    /// Parse the table's TOML text. A row with a schema option but no form,
    /// or a version that is not `X.Y.Z`, is refused.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: TableFile =
            toml::from_str(text).map_err(|error| format!("{ONE_SHOT_TABLE_ASSET}: {error}"))?;
        for row in &file.agent {
            if row.schema_option.is_some() != row.schema_form.is_some() {
                return Err(format!(
                    "{ONE_SHOT_TABLE_ASSET}: the {} row needs both `schema-option` and `schema-form`, or neither",
                    row.agent
                ));
            }
            parse_version(&row.min_version).ok_or_else(|| {
                format!(
                    "{ONE_SHOT_TABLE_ASSET}: the {} row's min-version {:?} is not X.Y.Z",
                    row.agent, row.min_version
                )
            })?;
        }
        Ok(Self { rows: file.agent })
    }

    /// Load the table through the ah-lib overlay chain.
    pub fn load(ah_lib: &ah_lib_loader::AhLib) -> Result<Self, String> {
        let text = ah_lib
            .load_path(ONE_SHOT_TABLE_ASSET)
            .map_err(|error| format!("{ONE_SHOT_TABLE_ASSET}: {error}"))?;
        Self::parse(&text)
    }

    /// The row for `agent` at `version`: the one with the highest
    /// `min-version` that is not above `version`. `None` when the agent has
    /// no row, or is older than every row.
    pub fn row(&self, agent: &str, version: &str) -> Option<&OneShotRow> {
        let installed = parse_version(version)?;
        self.rows
            .iter()
            .filter(|row| row.agent == agent)
            .filter_map(|row| parse_version(&row.min_version).map(|min| (min, row)))
            .filter(|(min, _)| *min <= installed)
            .max_by_key(|(min, _)| *min)
            .map(|(_, row)| row)
    }

    /// Whether `agent` has any row at all.
    pub fn knows(&self, agent: &str) -> bool {
        self.rows.iter().any(|row| row.agent == agent)
    }
}

/// `X.Y.Z` (a pre-release or build suffix ignored) as comparable numbers.
fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let triple = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(triple)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_ROWS: &str = r#"
[[agent]]
agent = "claude"
min-version = "2.1.0"
answer-args = ["--output-format", "json"]
output = "claude-json"

[[agent]]
agent = "claude"
min-version = "2.1.322"
answer-args = ["--output-format", "json"]
schema-option = "--json-schema"
schema-form = "inline"
output = "claude-json"
"#;

    /// The row with the highest min-version at or below the installed
    /// version wins; an older version or an unknown agent has none.
    #[test]
    #[serial_test::parallel(env)]
    fn the_row_follows_the_installed_version() {
        let table = OneShotTable::parse(TWO_ROWS).expect("parses");
        let newest = table.row("claude", "2.1.400").expect("a row");
        assert_eq!(newest.schema_option.as_deref(), Some("--json-schema"));
        let older = table.row("claude", "2.1.5").expect("a row");
        assert_eq!(older.schema_option, None);
        assert_eq!(table.row("claude", "2.0.9"), None);
        assert_eq!(table.row("codex", "9.9.9"), None);
        assert!(table.knows("claude") && !table.knows("codex"));
        assert_eq!(table.row("claude", "not a version"), None);
        assert!(table.row("claude", "2.1.322-beta.1").is_some());
    }

    /// A schema option without its form, an unknown key, and a malformed
    /// version are refused.
    #[test]
    #[serial_test::parallel(env)]
    fn malformed_rows_are_refused() {
        let no_form = "[[agent]]\nagent = \"x\"\nmin-version = \"1.0.0\"\nschema-option = \"--s\"\noutput = \"claude-json\"\n";
        assert!(OneShotTable::parse(no_form).unwrap_err().contains("schema-form"));
        let unknown = "[[agent]]\nagent = \"x\"\nmin-version = \"1.0.0\"\nmodel = \"m\"\noutput = \"claude-json\"\n";
        assert!(OneShotTable::parse(unknown).is_err());
        let version = "[[agent]]\nagent = \"x\"\nmin-version = \"1.0\"\noutput = \"claude-json\"\n";
        assert!(OneShotTable::parse(version).unwrap_err().contains("not X.Y.Z"));
    }

    /// The shipped table parses, and has a row for each agent measured
    /// through `ah` (specs/One-Shot-LLM-Calls.md § The per-agent table).
    #[test]
    #[serial_test::parallel(env)]
    fn the_shipped_table_parses() {
        let table = OneShotTable::load(&ah_lib_loader::AhLib::embedded())
            .expect("the shipped one-shot table parses");
        for (agent, version) in [
            ("claude", "2.1.322"),
            ("codex", "0.167.1"),
            ("gemini", "0.68.0"),
            ("agy", "1.5.18"),
        ] {
            assert!(
                table.row(agent, version).is_some(),
                "{agent} {version} has a row"
            );
        }
        let gemini = table.row("gemini", "0.68.0").expect("gemini");
        assert_eq!(gemini.approval_mode.as_deref(), Some("plan"));
        let claude = table.row("claude", "2.1.322").expect("claude");
        assert_eq!(claude.fresh_thread.as_deref(), Some("/clear"));
        assert_eq!(
            gemini.env.get("GEMINI_CLI_TRUST_WORKSPACE").map(String::as_str),
            Some("true")
        );
    }
}
