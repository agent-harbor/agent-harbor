// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rules of `[agent-config]` that a JSON Schema cannot state: item names,
//! prompt-template placeholders, permission-rule syntax, neutral tool names,
//! hook matchers, and the "exactly one of" and "required with" constraints.
//!
//! [`layer_faults`] checks one configuration layer and returns one fault per
//! problem, each naming the dotted key it is about and never quoting a value
//! (the configuration loader's rule: a configuration value may be a secret). The
//! loader turns them into `config_core::LayerFault`s, so a broken layer is
//! reported with its scope, its file and the key, the same way a schema failure
//! is (`specs/Configuration.md` § "A layer that does not load").
//!
//! The grammar each check implements is specified in
//! `specs/Shared-Agent-Configuration/Commands.md` (names, the template
//! language), `Subagents.md` (neutral tool names), `Permissions.md` (rule
//! syntax) and `Hooks.md` (events and matchers).

use std::collections::BTreeSet;

use super::schema::{
    AgentConfigSection, CommandEntry, HookEntry, McpServerEntry, McpTransport, RuleApply,
    RuleEntry, SkillEntry, SubagentEntry,
};
use super::{AGENT_CONFIG_SECTION, NamedEntry};

/// The neutral tool names (`specs/Shared-Agent-Configuration/Subagents.md`
/// § Neutral tool names), besides the `mcp:<server>[:<tool>]` forms.
pub const NEUTRAL_TOOLS: &[&str] = &[
    "read",
    "search",
    "edit",
    "write",
    "shell",
    "web-fetch",
    "web-search",
    "subagent",
    "skill",
    "todo",
];

/// The neutral tools a permission rule may give a pattern to
/// (`Permissions.md` § Rule syntax).
pub const PATTERN_TOOLS: &[&str] = &["shell", "read", "edit", "write", "web-fetch"];

/// The longest part of an item name (`Commands.md` § Keys).
pub const MAX_NAME_PART_LEN: usize = 64;

/// A neutral tool name, parsed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NeutralTool {
    /// One of [`NEUTRAL_TOOLS`].
    Builtin(&'static str),
    /// `mcp:<server>` (every tool of the server) or `mcp:<server>:<tool>`.
    Mcp {
        /// The server's name.
        server: String,
        /// The tool, or every tool when absent.
        tool: Option<String>,
    },
}

impl std::fmt::Display for NeutralTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Builtin(name) => f.write_str(name),
            Self::Mcp { server, tool: None } => write!(f, "mcp:{server}"),
            Self::Mcp {
                server,
                tool: Some(tool),
            } => write!(f, "mcp:{server}:{tool}"),
        }
    }
}

/// Parse a neutral tool name: one of [`NEUTRAL_TOOLS`], `mcp:<server>` or
/// `mcp:<server>:<tool>`.
pub fn parse_neutral_tool(text: &str) -> Result<NeutralTool, String> {
    if let Some(builtin) = NEUTRAL_TOOLS.iter().find(|name| **name == text) {
        return Ok(NeutralTool::Builtin(builtin));
    }
    if let Some(rest) = text.strip_prefix("mcp:") {
        let (server, tool) = match rest.split_once(':') {
            Some((server, tool)) => (server, Some(tool)),
            None => (rest, None),
        };
        validate_name_part(server).map_err(|problem| format!("MCP server name: {problem}"))?;
        if let Some(tool) = tool {
            validate_mcp_tool_name(tool)?;
        }
        return Ok(NeutralTool::Mcp {
            server: server.to_string(),
            tool: tool.map(str::to_string),
        });
    }
    Err(format!(
        "`{text}` is not a neutral tool name (one of {}, `mcp:<server>` or \
         `mcp:<server>:<tool>`)",
        NEUTRAL_TOOLS.join(", ")
    ))
}

/// An MCP tool name: ASCII letters, digits, `_`, `-` and `.`, 1–128 characters
/// (the MCP specification leaves the alphabet to the server; these are the
/// characters every surveyed agent accepts in a qualified tool name).
fn validate_mcp_tool_name(tool: &str) -> Result<(), String> {
    if tool.is_empty() || tool.len() > 128 {
        return Err("an MCP tool name is 1 to 128 characters".to_string());
    }
    if !tool.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err(
            "an MCP tool name holds only ASCII letters, digits, `_`, `-` and `.`".to_string(),
        );
    }
    Ok(())
}

/// A permission rule, parsed (`Permissions.md` § Rule syntax).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PermissionRule {
    /// The tool the rule is about.
    pub tool: NeutralTool,
    /// The pattern in parentheses, or `None` for a bare tool (every call).
    pub pattern: Option<String>,
}

/// Parse `<tool>(<pattern>)` or a bare `<tool>`.
///
/// Only `shell`, `read`, `edit`, `write` and `web-fetch` take a pattern; a
/// `web-fetch` pattern is `domain:<host-glob>`. The pattern runs from the first
/// `(` to the final `)`, so a shell pattern may itself contain parentheses.
pub fn parse_permission_rule(text: &str) -> Result<PermissionRule, String> {
    let Some(open) = text.find('(') else {
        return Ok(PermissionRule {
            tool: parse_neutral_tool(text)?,
            pattern: None,
        });
    };
    let Some(inner) = text[open + 1..].strip_suffix(')') else {
        return Err(
            "the rule is not well formed: a pattern is written `<tool>(<pattern>)`, ending in `)`"
                .to_string(),
        );
    };
    let tool = parse_neutral_tool(&text[..open])?;
    let NeutralTool::Builtin(name) = &tool else {
        return Err(
            "the rule gives an MCP tool a pattern; write `mcp:<server>` or `mcp:<server>:<tool>`"
                .to_string(),
        );
    };
    if !PATTERN_TOOLS.contains(name) {
        return Err(format!(
            "`{name}` takes no pattern; only {} do",
            PATTERN_TOOLS.join(", ")
        ));
    }
    if inner.trim().is_empty() {
        return Err(format!(
            "the rule has an empty pattern; write the bare tool `{name}` for every call"
        ));
    }
    if *name == "web-fetch" {
        let host = inner
            .strip_prefix("domain:")
            .ok_or_else(|| "a web-fetch pattern is `domain:<host-glob>`".to_string())?;
        if host.is_empty()
            || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '*'))
        {
            return Err(
                "the web-fetch host glob holds only letters, digits, `-`, `.` and `*`".to_string(),
            );
        }
    }
    Ok(PermissionRule {
        tool,
        pattern: Some(inner.to_string()),
    })
}

/// Match `text` against a glob of `*` (any run, possibly empty) and `?` (one
/// character). Used for hook matchers over neutral tool names.
pub fn glob_matches(glob: &str, text: &str) -> bool {
    fn go(glob: &[char], text: &[char]) -> bool {
        match glob.split_first() {
            None => text.is_empty(),
            Some(('*', rest)) => (0..=text.len()).any(|skip| go(rest, &text[skip..])),
            Some(('?', rest)) => !text.is_empty() && go(rest, &text[1..]),
            Some((c, rest)) => text.first() == Some(c) && go(rest, &text[1..]),
        }
    }
    let glob: Vec<char> = glob.chars().collect();
    let text: Vec<char> = text.chars().collect();
    go(&glob, &text)
}

/// Validate a hook `matcher`: a neutral tool name, or a glob over them
/// (`*`, `edit`, `web-*`, `mcp:github:*`).
///
/// A glob that is not under `mcp:` must match at least one built-in neutral
/// tool, so a misspelled matcher (`Bash`, `edti*`) is refused rather than
/// silently matching nothing.
pub fn validate_hook_matcher(matcher: &str) -> Result<(), String> {
    if matcher.is_empty() {
        return Err("an empty matcher matches nothing; omit it to match every tool".into());
    }
    let has_glob = matcher.contains(['*', '?']);
    if !has_glob {
        return parse_neutral_tool(matcher).map(|_| ());
    }
    if let Some(rest) = matcher.strip_prefix("mcp:") {
        if rest.is_empty()
            || !rest.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '*' | '?')
            })
        {
            return Err(format!(
                "`{matcher}`: an MCP matcher is `mcp:<server-glob>` or `mcp:<server-glob>:<tool-glob>`"
            ));
        }
        return Ok(());
    }
    if NEUTRAL_TOOLS.iter().any(|tool| glob_matches(matcher, tool))
        || glob_matches(matcher, "mcp:x")
    {
        Ok(())
    } else {
        Err(format!(
            "`{matcher}` matches no neutral tool name ({})",
            NEUTRAL_TOOLS.join(", ")
        ))
    }
}

/// One part of an item name: lowercase ASCII letters, digits and `-`, 1–64
/// characters.
pub fn validate_name_part(part: &str) -> Result<(), String> {
    if part.is_empty() || part.len() > MAX_NAME_PART_LEN {
        return Err(format!(
            "`{part}` is not a valid name: each part is 1 to {MAX_NAME_PART_LEN} characters"
        ));
    }
    if !part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err(format!(
            "`{part}` is not a valid name: use lowercase ASCII letters, digits and `-`"
        ));
    }
    Ok(())
}

/// A name that a folder or a file is called by: ASCII letters, digits, `-` and
/// `_`, with `.` between them, 1–64 characters, the first a letter or a digit. It
/// is one part of a path on every system, so a name that Windows keeps for a
/// device is none.
pub fn validate_folder_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_NAME_PART_LEN {
        return Err(format!(
            "not a valid name: it is 1 to {MAX_NAME_PART_LEN} characters"
        ));
    }
    if !name.starts_with(|first: char| first.is_ascii_alphanumeric())
        || name.ends_with('.')
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(
            "not a valid name: use ASCII letters, digits, `-` and `_`, with `.` between them, \
             and begin with a letter or a digit"
                .to_string(),
        );
    }
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let numbered = ["COM", "LPT"]
        .iter()
        .filter_map(|device| stem.strip_prefix(device))
        .any(|number| matches!(number.as_bytes(), [b'0'..=b'9']));
    if numbered || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) {
        return Err("not a valid name: Windows keeps it for a device".to_string());
    }
    Ok(())
}

/// A command name: name parts separated by `:` (`review`, `git:commit`).
pub fn validate_command_name(name: &str) -> Result<(), String> {
    name.split(':').try_for_each(validate_name_part)
}

/// A subagent, rule, skill or MCP server name: one name part (no `:`).
pub fn validate_item_name(name: &str) -> Result<(), String> {
    if name.contains(':') {
        return Err(format!(
            "`{name}` is not a valid name: only command names may be namespaced with `:`"
        ));
    }
    validate_name_part(name)
}

/// A command argument name: `[a-z][a-z0-9_]*`.
pub fn validate_argument_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a valid argument name: use `[a-z][a-z0-9_]*`"
        ))
    }
}

/// An environment variable name: `[A-Za-z_][A-Za-z0-9_]*`.
pub fn validate_env_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a valid environment variable name: use `[A-Za-z_][A-Za-z0-9_]*`"
        ))
    }
}

/// An agent, as Shared Agent Configuration names it (`claude`, `cursor`,
/// `cursor-cli`, `agy`, …; `Agent-Specific.md` § Agent names): a name or an
/// alias of [`super::agents::CONFIG_AGENT_NAMES`], exactly. The `ah <agent>`
/// launcher spellings are not read here: `cursor` is the Cursor GUI in
/// configuration and the Cursor CLI on the command line.
pub fn validate_agent_name(name: &str) -> Result<(), String> {
    if super::agents::config_agent(name).is_some() {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not an agent name of Shared Agent Configuration (one of {})",
            super::agents::accepted_spellings()
        ))
    }
}

/// A hook `id`: `[A-Za-z0-9._-]+`, as `[[branch.ensure-privileged-session-prerequisites]]`
/// ids are.
pub fn validate_hook_id(id: &str) -> Result<(), String> {
    if !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        Ok(())
    } else {
        Err(format!(
            "`{id}` is not a valid hook id: use ASCII letters, digits, `.`, `_` and `-`"
        ))
    }
}

/// A workspace-relative path or glob: not absolute, no `..` component.
fn validate_workspace_relative(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("an empty path".to_string());
    }
    if path.starts_with('/') || path.starts_with('\\') || path.starts_with('~') {
        return Err("the path is not relative to the workspace root".to_string());
    }
    if path.as_bytes().get(1) == Some(&b':') {
        return Err("the path is a drive path, not relative to the workspace root".to_string());
    }
    if path.split(['/', '\\']).any(|component| component == "..") {
        return Err("the path leaves the workspace through `..`".to_string());
    }
    Ok(())
}

/// The placeholder kinds a template uses: its **feature set**
/// (`Commands.md` § Template language). A command reaches an agent only when
/// the agent supports every feature in the set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TemplateFeatures {
    /// `$ARGUMENTS`.
    pub arguments: bool,
    /// `$1`…`$9` or a named argument.
    pub positional: bool,
    /// `!{<command>}`: shell expansion, security-critical.
    pub shell: bool,
    /// `@{<path>}`: a file's contents.
    pub file: bool,
}

impl TemplateFeatures {
    /// Whether the template uses no placeholder at all, so the arguments are
    /// appended after a blank line.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What [`analyse_template`] found in a valid template.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemplateAnalysis {
    /// The feature set.
    pub features: TemplateFeatures,
    /// The text of each `!{…}`, in order.
    pub shell_commands: Vec<String>,
    /// The path of each `@{…}`, in order.
    pub file_paths: Vec<String>,
    /// The highest positional argument the template reads (0 when none).
    pub max_position: usize,
}

/// Where a placeholder scan runs: the template's own text, or the inside of a
/// `!{…}` block, where an unknown `$NAME` is the shell's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanContext {
    Template,
    Shell,
    FilePath,
}

/// Check a prompt template and report its feature set.
///
/// The grammar (`Commands.md` § Template language):
///
/// - `$$` is a literal `$`;
/// - `$ARGUMENTS`, `$1`…`$9` and `$<name>` for a name in `arguments` are
///   placeholders; any other `$<identifier>`, `$0` and `$10` are refused, as is
///   a `$` followed by anything else;
/// - inside `!{…}` an unknown `$<identifier>` (and a `$` before anything else)
///   is the shell's and passes through unchanged, so `!{echo $HOME}` works;
/// - `!{` and `@{` each need a matching `}`; braces nest inside them, so
///   `!{awk '{print}' f}` is one block;
/// - an `@{…}` path is relative to the workspace root and does not leave it.
///
/// `arguments` is the command's `arguments` list.
pub fn analyse_template(text: &str, arguments: &[String]) -> Result<TemplateAnalysis, String> {
    let mut analysis = TemplateAnalysis::default();
    scan(text, arguments, ScanContext::Template, &mut analysis)?;
    Ok(analysis)
}

fn scan(
    text: &str,
    arguments: &[String],
    context: ScanContext,
    analysis: &mut TemplateAnalysis,
) -> Result<(), String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '$' => i = scan_dollar(&chars, i, arguments, context, analysis)?,
            c @ ('!' | '@')
                if context == ScanContext::Template && chars.get(i + 1) == Some(&'{') =>
            {
                let (inner, next) = block(&chars, i + 2)
                    .ok_or_else(|| format!("unbalanced `{c}{{`: no matching `}}` closes it"))?;
                if inner.trim().is_empty() {
                    return Err(format!("an empty `{c}{{}}` block"));
                }
                if c == '!' {
                    analysis.features.shell = true;
                    scan(&inner, arguments, ScanContext::Shell, analysis)?;
                    analysis.shell_commands.push(inner);
                } else {
                    analysis.features.file = true;
                    validate_workspace_relative(inner.trim())
                        .map_err(|problem| format!("`@{{…}}`: {problem}"))?;
                    scan(&inner, arguments, ScanContext::FilePath, analysis)?;
                    analysis.file_paths.push(inner);
                }
                i = next;
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// The text of a `{`-opened block starting at `start` (just after the `{`),
/// with nested braces balanced, and the index after its closing `}`.
fn block(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut depth = 1usize;
    for (offset, c) in chars[start..].iter().enumerate() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let end = start + offset;
                    return Some((chars[start..end].iter().collect(), end + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// Scan the placeholder at `chars[at] == '$'`; returns the index after it.
fn scan_dollar(
    chars: &[char],
    at: usize,
    arguments: &[String],
    context: ScanContext,
    analysis: &mut TemplateAnalysis,
) -> Result<usize, String> {
    let shell = context == ScanContext::Shell;
    match chars.get(at + 1) {
        Some('$') => Ok(at + 2),
        Some(c) if c.is_ascii_digit() => {
            let digits: String =
                chars[at + 1..].iter().take_while(|c| c.is_ascii_digit()).collect();
            let position: usize = digits.parse().unwrap_or(0);
            if digits.len() == 1 && (1..=9).contains(&position) {
                analysis.features.positional = true;
                analysis.max_position = analysis.max_position.max(position);
                Ok(at + 2)
            } else if shell {
                Ok(at + 1 + digits.len())
            } else {
                Err(format!(
                    "`${digits}` is not a placeholder: positional arguments are `$1` to `$9`"
                ))
            }
        }
        Some(c) if c.is_ascii_alphabetic() || *c == '_' => {
            let identifier: String = chars[at + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .collect();
            let next = at + 1 + identifier.chars().count();
            if identifier == "ARGUMENTS" {
                analysis.features.arguments = true;
                Ok(next)
            } else if let Some(index) = arguments.iter().position(|name| *name == identifier) {
                analysis.features.positional = true;
                analysis.max_position = analysis.max_position.max(index + 1);
                Ok(next)
            } else if shell {
                Ok(next)
            } else {
                let named = if arguments.is_empty() {
                    "no names: the command sets no `arguments`".to_string()
                } else {
                    format!("the names in `arguments`: {}", arguments.join(", "))
                };
                Err(format!(
                    "unknown placeholder `${identifier}` (the placeholders are `$ARGUMENTS`, \
                     `$1` to `$9`, `$$`, and {named})"
                ))
            }
        }
        _ if shell => Ok(at + 1),
        _ => Err("a lone `$` is not a placeholder; write `$$` for a literal `$`".to_string()),
    }
}

/// The problems of one layer's `[agent-config]` section, as `(dotted key,
/// problem)` pairs; empty when the layer has no section or the section is
/// sound.
///
/// A section that does not deserialize is left to the schema validator, which
/// already names the key and the reason; this reports only what the schema
/// cannot say.
pub fn layer_faults(layer: &serde_json::Value) -> Vec<(String, String)> {
    let Some(section) = layer.get(AGENT_CONFIG_SECTION) else {
        return Vec::new();
    };
    match serde_json::from_value::<AgentConfigSection>(section.clone()) {
        Ok(section) => section_faults(&section),
        // The schema check reports the table that does not match; for the
        // agents' tables, say which agent a misplaced key belongs to and
        // which names are reserved (`Agent-Specific.md` § The agent table).
        Err(_) => raw_agents_faults(section),
    }
}

/// The faults of `agent-config.agents` that only the written document
/// shows, because the typed table refuses to load: a name that is not an
/// agent (a reserved one named so), and a key of one agent set under
/// another (`agents.claude.model-verbosity`: "an error naming both").
fn raw_agents_faults(section: &serde_json::Value) -> Vec<(String, String)> {
    use super::agents::{
        RESERVED_AGENTS, accepted_spellings, canonical_agent, owner_of, specific_key,
    };
    let mut faults = Faults::default();
    let Some(agents) = section.get("agents").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    for (name, table) in agents {
        let Some(agent) = canonical_agent(name) else {
            let problem = if RESERVED_AGENTS.contains(&name.as_str()) {
                format!("`{name}` is reserved for a launcher to come; no launcher exists yet")
            } else {
                format!(
                    "`{name}` is not an agent name of Shared Agent Configuration (one of {})",
                    accepted_spellings()
                )
            };
            faults.push(format!("agents.{name}"), problem);
            continue;
        };
        let entries = table.as_object().cloned().unwrap_or_default();
        for (key, value) in &entries {
            let mut alone = serde_json::Map::new();
            alone.insert(key.clone(), value.clone());
            let fits = super::agents::fits_agent_table(agent, &serde_json::Value::Object(alone));
            if fits {
                continue;
            }
            if specific_key(agent, key).is_some() || owner_of(key).is_none() {
                // The agent's own key or a common one, with a value that does
                // not fit it (an unknown key is the schema check's to name).
                if !unknown_common_key(key) {
                    faults.push(
                        format!("agents.{name}.{key}"),
                        "the value does not fit the key (its type or its allowed values)".into(),
                    );
                }
                continue;
            }
            if let Some(owner) = owner_of(key) {
                faults.push(
                    format!("agents.{name}.{key}"),
                    format!("`{key}` is a key of {owner}, not of {agent}"),
                );
            }
        }
    }
    faults.into_inner()
}

/// Whether `key` is neither an agent table's common key nor any agent's own
/// key: a misspelling, which the schema check reports as unexpected.
fn unknown_common_key(key: &str) -> bool {
    use super::agents::SPECIFIC_KEYS;
    !super::agents::is_common_key(key) && !SPECIFIC_KEYS.iter().any(|spec| spec.key == key)
}

/// The faults of the typed `agent-config.agents` table: an agent spelled
/// twice, the per-agent forms (checked as the shared keys are), the
/// per-agent-only keys, the agent's own keys and the native pass-through.
fn agents_faults(faults: &mut Faults, table: &super::schema::AgentsTable) {
    use super::agents::{CONFIG_AGENT_NAMES, DEPRECATED_ALIASES, agent_views};
    let views = agent_views(table);
    // One agent written under two of its spellings (`cursor` and
    // `cursor-gui`, `antigravity-cli` and `agy`) in one layer: the layer is
    // at fault, whichever spelling it meant (`Agent-Specific.md` § Agent
    // names). Each spelling after the first is reported at its own key.
    for agent in CONFIG_AGENT_NAMES {
        let spellings: Vec<&str> =
            views.iter().filter(|v| v.agent == agent.name).map(|v| v.spelling).collect();
        if let [first, rest @ ..] = spellings.as_slice() {
            for spelling in rest {
                faults.push(
                    format!("agents.{spelling}"),
                    format!(
                        "`{first}` and `{spelling}` are the same agent (`{}`); this layer sets both",
                        agent.name
                    ),
                );
            }
        }
    }
    for view in &views {
        let base = format!("agents.{}", view.spelling);
        // The per-agent forms, checked exactly as the shared keys are.
        for (key, problem) in section_faults(&view.section) {
            let rest = key.strip_prefix(&format!("{AGENT_CONFIG_SECTION}.")).unwrap_or(&key);
            faults.push(format!("{base}.{rest}"), problem);
        }
        let only = &view.per_agent_only;
        if let Some(model) = &only.model {
            faults.nonempty(&format!("{base}.model"), model);
        }
        if let Some(models) = &only.fallback_models {
            let key = format!("{base}.fallback-models");
            if models.len() > MAX_FALLBACK_MODELS {
                faults.push(
                    key.clone(),
                    format!("at most {MAX_FALLBACK_MODELS} fallback models are tried"),
                );
            }
            for (index, model) in models.iter().enumerate() {
                faults.nonempty(&format!("{key}.{index}"), model);
            }
        }
        if let Some(model) = &only.secondary_model {
            faults.nonempty(&format!("{base}.secondary-model"), model);
        }
        for alias in DEPRECATED_ALIASES.iter().filter(|alias| alias.agent == view.agent) {
            let set = alias
                .alias
                .split('.')
                .try_fold(
                    &serde_json::Value::Object(view.specific.clone()),
                    |value, part| value.get(part),
                )
                .is_some();
            let replacement_set = match alias.key {
                "secondary-model" => only.secondary_model.is_some(),
                _ => false,
            };
            if set && replacement_set {
                faults.push(
                    format!("{base}.{}", alias.alias),
                    format!(
                        "the deprecated `{}` and `{}` are one key; this layer sets both",
                        alias.alias, alias.key
                    ),
                );
            }
        }
        specific_faults(faults, &base, &view.specific);
        native_faults(faults, &format!("{base}.native"), &view.native);
        for (id, file) in &view.native_files {
            if let Some(file) = file.as_object() {
                native_faults(faults, &format!("{base}.native-files.{id}"), file);
            }
        }
    }
}

/// The checks of the agent-specific keys the schema cannot state.
fn specific_faults(
    faults: &mut Faults,
    base: &str,
    specific: &serde_json::Map<String, serde_json::Value>,
) {
    for (name, formatter) in specific
        .get("formatters")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
    {
        let key = format!("{base}.formatters.{name}");
        if let Err(problem) = validate_item_name(name) {
            faults.push(key.clone(), problem);
        }
        let toggle = formatter
            .as_object()
            .is_some_and(|table| table.len() == 1 && table.contains_key("enabled"));
        if toggle {
            continue;
        }
        let command = formatter.get("command").and_then(serde_json::Value::as_array);
        if command.is_none_or(|argv| {
            argv.first()
                .and_then(serde_json::Value::as_str)
                .is_none_or(|p| p.trim().is_empty())
        }) {
            faults.push(
                format!("{key}.command"),
                "a formatter definition needs a command (argv) with a program first".into(),
            );
        }
    }
    for (name, _) in specific
        .get("model-aliases")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flatten()
    {
        if name.trim().is_empty() {
            faults.push(
                format!("{base}.model-aliases"),
                "an alias name is not empty".into(),
            );
        }
    }
    for list in [
        "builtin-extensions",
        "recipe-paths",
        "search-paths",
        "secret-env-vars",
    ] {
        for (index, entry) in specific
            .get(list)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            if entry.as_str().is_none_or(|text| text.trim().is_empty()) {
                faults.push(
                    format!("{base}.{list}.{index}"),
                    "the value is empty".into(),
                );
            }
        }
    }
    if let Some(repo) = specific.get("recipe-repo").and_then(serde_json::Value::as_str) {
        let valid = repo.split_once('/').is_some_and(|(owner, name)| {
            !owner.is_empty() && !name.is_empty() && !name.contains('/')
        });
        if !valid {
            faults.push(
                format!("{base}.recipe-repo"),
                "a recipe repository is `owner/repo`".into(),
            );
        }
    }
    if let Some(name) = specific.get("model-variant").and_then(serde_json::Value::as_str) {
        faults.nonempty(&format!("{base}.model-variant"), name);
    }
    if let Some(language) = specific.get("language").and_then(serde_json::Value::as_str) {
        faults.nonempty(&format!("{base}.language"), language);
    }
}

/// The checks of a native table (`Agent-Specific.md` § The native
/// pass-through, Values): a TOML date or time has no JSON or YAML form, and
/// a key is not empty.
fn native_faults(
    faults: &mut Faults,
    key: &str,
    table: &serde_json::Map<String, serde_json::Value>,
) {
    for (name, value) in table {
        let path = format!(
            "{key}.{}",
            super::launcher_owned::dotted_native_path(std::slice::from_ref(name))
        );
        if name.is_empty() {
            faults.push(path, "a native key is not empty".into());
            continue;
        }
        native_value_faults(faults, &path, value);
    }
}

fn native_value_faults(faults: &mut Faults, path: &str, value: &serde_json::Value) {
    match value {
        serde_json::Value::Object(inner) if inner.contains_key(TOML_DATETIME_KEY) => faults.push(
            path.to_string(),
            "a TOML date or time has no JSON or YAML form; write it as a string".into(),
        ),
        serde_json::Value::Object(inner) => native_faults(faults, path, inner),
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                native_value_faults(faults, &format!("{path}.{index}"), item);
            }
        }
        _ => {}
    }
}

/// The member a TOML date or time becomes when the `toml` crate's value is
/// serialized as JSON (the configuration loader's TOML-to-JSON conversion).
const TOML_DATETIME_KEY: &str = "$__toml_private_datetime";

/// The problems of one typed section (see [`layer_faults`]).
pub fn section_faults(section: &AgentConfigSection) -> Vec<(String, String)> {
    let mut faults = Faults::default();
    for (name, entry) in &section.commands {
        command_faults(&mut faults, name, entry);
    }
    let instructions = &section.instructions;
    if let Some(text) = &instructions.text {
        faults.nonempty("instructions.text", text);
    }
    for (index, file) in instructions.files.iter().flatten().enumerate() {
        faults.nonempty(&format!("instructions.files.{index}"), file);
    }
    for (name, entry) in &section.rules {
        rule_faults(&mut faults, name, entry);
    }
    for (name, entry) in &section.skills {
        skill_faults(&mut faults, name, entry);
    }
    for (name, entry) in &section.mcp_servers {
        mcp_server_faults(&mut faults, name, entry);
    }
    for (name, entry) in &section.subagents {
        subagent_faults(&mut faults, name, entry);
    }
    hook_faults(&mut faults, &section.hooks);
    let permissions = &section.permissions;
    for (list, rules) in [
        ("allow", &permissions.allow),
        ("ask", &permissions.ask),
        ("deny", &permissions.deny),
    ] {
        for (index, rule) in rules.iter().flatten().enumerate() {
            if let Err(problem) = parse_permission_rule(rule) {
                faults.push(format!("permissions.{list}.{index}"), problem);
            }
        }
    }
    agents_faults(&mut faults, &section.agents);
    for (tier, models) in [
        ("fast", &section.model_tiers.fast),
        ("balanced", &section.model_tiers.balanced),
        ("strongest", &section.model_tiers.strongest),
    ] {
        let mut written: Vec<(&str, &str)> = Vec::new();
        for (agent, model) in models.iter().flatten() {
            let key = format!("model-tiers.{tier}.{agent}");
            if let Err(problem) = validate_agent_name(agent) {
                faults.push(key.clone(), problem);
            }
            // Two spellings of one agent in one layer's tier, as in the
            // agent table (`Agent-Specific.md` § Agent names).
            if let Some(canonical) = super::agents::canonical_agent(agent) {
                if let Some((first, _)) = written.iter().find(|(_, seen)| *seen == canonical) {
                    faults.push(
                        key.clone(),
                        format!(
                            "`{first}` and `{agent}` are the same agent (`{canonical}`); \
                             this layer sets both"
                        ),
                    );
                }
                written.push((agent, canonical));
            }
            faults.nonempty(&key, model);
        }
    }
    for name in section.env.keys() {
        if let Err(problem) = validate_env_name(name)
            .and_then(|()| super::launcher_env::validate_not_launcher_owned(name))
        {
            faults.push(format!("env.{name}"), problem);
        }
    }
    for (index, pattern) in section.context.ignore.iter().flatten().enumerate() {
        faults.nonempty(&format!("context.ignore.{index}"), pattern);
    }
    if let Some(status_line) = &section.ui.status_line {
        if status_line.first().is_none_or(|program| program.trim().is_empty()) {
            faults.push(
                "ui.status-line".into(),
                "the status line command needs a program as its first element".into(),
            );
        }
    }
    promoted_key_faults(&mut faults, section);
    faults.into_inner()
}

/// The checks of the keys SAC-M11 promoted from the agent-specific survey
/// (`Session-Settings.md` § Session behaviour, § Tools and shell, the
/// promoted `ui.*` keys and the per-agent model keys; `Agent-Sandbox.md`;
/// `LSP.md`).
fn promoted_key_faults(faults: &mut Faults, section: &AgentConfigSection) {
    if let Some(threshold) = section.compaction.threshold {
        if !(threshold > 0.0 && threshold <= 1.0) {
            faults.push(
                "compaction.threshold".into(),
                "the threshold is a share of the context window: above 0 and at most 1".into(),
            );
        }
    }
    for (key, value) in [
        ("max-turns", section.max_turns.map(u64::from)),
        (
            "session-retention-days",
            section.session_retention_days.map(u64::from),
        ),
        (
            "shell-timeout-secs",
            section.shell_timeout_secs.map(u64::from),
        ),
        ("context-window", section.context_window),
    ] {
        if value == Some(0) {
            faults.push(key.into(), "the value is at least 1".into());
        }
    }
    if let Some(timeout) = &section.headless_timeout {
        if let Err(problem) = parse_duration_secs(timeout) {
            faults.push("headless-timeout".into(), problem);
        }
    }
    if let Some(style) = &section.output_style {
        faults.nonempty("output-style", style);
    }
    for (name, entry) in &section.output_styles {
        let key = format!("output-styles.{name}");
        if let Err(problem) = validate_item_name(name) {
            faults.push(key.clone(), problem);
        }
        if entry.is_toggle() {
            continue;
        }
        faults.description(&key, &entry.description);
        faults.exactly_one(
            &key,
            ("prompt", &entry.prompt),
            ("prompt-file", &entry.prompt_file),
        );
        faults.agents(&key, &entry.agents);
    }
    for (index, tool) in section.disabled_tools.iter().flatten().enumerate() {
        if let Err(problem) = parse_neutral_tool(tool) {
            faults.push(format!("disabled-tools.{index}"), problem);
        }
    }
    if let Some(shell) = &section.shell {
        faults.nonempty("shell", shell);
    }
    for (index, glob) in section.tool_environment.exclude.iter().flatten().enumerate() {
        let valid = !glob.is_empty()
            && glob.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '*' | '?'));
        if !valid {
            faults.push(
                format!("tool-environment.exclude.{index}"),
                "a variable-name glob holds only ASCII letters, digits, `_`, `*` and `?`".into(),
            );
        }
    }
    for (index, path) in section.additional_directories.iter().flatten().enumerate() {
        if let Err(problem) = validate_host_path(path) {
            faults.push(format!("additional-directories.{index}"), problem);
        }
    }
    let sandbox = &section.agent_sandbox;
    for (index, path) in sandbox.writable_paths.iter().flatten().enumerate() {
        if let Err(problem) = validate_host_path(path) {
            faults.push(format!("agent-sandbox.writable-paths.{index}"), problem);
        }
    }
    for (index, glob) in sandbox.denied_paths.iter().flatten().enumerate() {
        faults.nonempty(&format!("agent-sandbox.denied-paths.{index}"), glob);
    }
    for (list, domains) in [
        ("allowed-domains", &sandbox.allowed_domains),
        ("denied-domains", &sandbox.denied_domains),
    ] {
        for (index, host) in domains.iter().flatten().enumerate() {
            if let Err(problem) = validate_host_glob(host) {
                faults.push(format!("agent-sandbox.{list}.{index}"), problem);
            }
        }
    }
    for (name, server) in &section.lsp.servers {
        lsp_server_faults(faults, name, server);
    }
    if let Some(editor) = &section.ui.editor {
        if editor.first().is_none_or(|program| program.trim().is_empty()) {
            faults.push(
                "ui.editor".into(),
                "the editor command needs a program as its first element".into(),
            );
        }
    }
}

/// The most fallback models a per-agent `fallback-models` lists
/// (`Session-Settings.md` § Model and reasoning effort).
pub const MAX_FALLBACK_MODELS: usize = 3;

/// A duration of a non-interactive run (`headless-timeout`): a whole,
/// positive number followed by `s`, `m` or `h` (`"90s"`, `"30m"`, `"2h"`), in
/// seconds. The agents' own duration syntaxes (Go's `time.ParseDuration` for
/// Antigravity, MiniMax Code's `30s`/`2m`) all accept this subset.
pub fn parse_duration_secs(text: &str) -> Result<u64, String> {
    let problem = || {
        "a duration is a whole number followed by `s`, `m` or `h` (`\"30m\"`), above zero"
            .to_string()
    };
    let unit = text.chars().last().ok_or_else(problem)?;
    let factor = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return Err(problem()),
    };
    let digits = &text[..text.len() - 1];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(problem());
    }
    let amount: u64 = digits.parse().map_err(|_| problem())?;
    amount.checked_mul(factor).filter(|secs| *secs > 0).ok_or_else(problem)
}

/// A path on the host outside the workspace: absolute, or `~/`-relative.
fn validate_host_path(path: &str) -> Result<(), String> {
    let absolute = path.starts_with('/')
        || path.starts_with("~/")
        || (path.as_bytes().get(1) == Some(&b':')
            && path.as_bytes().get(2).is_some_and(|c| *c == b'\\' || *c == b'/'));
    if !absolute {
        return Err("the path is absolute or starts with `~/`".to_string());
    }
    if path.split(['/', '\\']).any(|component| component == "..") {
        return Err("the path holds a `..` component".to_string());
    }
    Ok(())
}

/// A host glob of a sandbox domain list: letters, digits, `-`, `.` and `*`.
fn validate_host_glob(host: &str) -> Result<(), String> {
    if !host.is_empty()
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '*'))
    {
        Ok(())
    } else {
        Err("a host glob holds only letters, digits, `-`, `.` and `*`".to_string())
    }
}

fn lsp_server_faults(faults: &mut Faults, name: &str, entry: &super::schema::LspServerEntry) {
    let key = format!("lsp.servers.{name}");
    if let Err(problem) = validate_item_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    match &entry.command {
        None => faults.push(key.clone(), "a definition needs a `command`".into()),
        Some(argv) if argv.first().is_none_or(|program| program.trim().is_empty()) => faults.push(
            format!("{key}.command"),
            "the command needs a program as its first element".into(),
        ),
        Some(_) => {}
    }
    match &entry.languages {
        None => faults.push(key.clone(), "a definition needs `languages`".into()),
        Some(languages) if languages.is_empty() => {
            faults.push(format!("{key}.languages"), "`languages` is empty".into())
        }
        Some(languages) => {
            for (extension, language) in languages {
                let valid = extension.len() > 1
                    && extension.starts_with('.')
                    && extension[1..]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                if !valid {
                    faults.push(
                        format!("{key}.languages"),
                        format!("`{extension}` is not a file extension such as `.rs`"),
                    );
                }
                faults.nonempty(&format!("{key}.languages.{extension}"), language);
            }
        }
    }
    for variable in entry.env.iter().flat_map(|env| env.keys()) {
        if let Err(problem) = validate_env_name(variable)
            .and_then(|()| super::launcher_env::validate_not_launcher_owned(variable))
        {
            faults.push(format!("{key}.env.{variable}"), problem);
        }
    }
    faults.agents(&key, &entry.agents);
}

/// Faults keyed under `agent-config.`.
#[derive(Default)]
struct Faults(Vec<(String, String)>);

impl Faults {
    fn push(&mut self, key: String, problem: String) {
        self.0.push((format!("{AGENT_CONFIG_SECTION}.{key}"), problem));
    }

    fn nonempty(&mut self, key: &str, value: &str) {
        if value.trim().is_empty() {
            self.push(key.to_string(), "the value is empty".to_string());
        }
    }

    fn agents(&mut self, key: &str, agents: &Option<Vec<String>>) {
        for (index, agent) in agents.iter().flatten().enumerate() {
            if let Err(problem) = validate_agent_name(agent) {
                self.push(format!("{key}.agents.{index}"), problem);
            }
        }
    }

    /// Exactly one of two file-reference keys.
    fn exactly_one(
        &mut self,
        key: &str,
        (a, a_value): (&str, &Option<String>),
        (b, b_value): (&str, &Option<String>),
    ) {
        match (a_value, b_value) {
            (Some(_), Some(_)) => self.push(
                key.to_string(),
                format!("set exactly one of `{a}` and `{b}`, not both"),
            ),
            (None, None) => self.push(
                key.to_string(),
                format!("a definition needs `{a}` or `{b}`"),
            ),
            (Some(value), None) => self.nonempty(&format!("{key}.{a}"), value),
            (None, Some(value)) => self.nonempty(&format!("{key}.{b}"), value),
        }
    }

    fn description(&mut self, key: &str, description: &Option<String>) {
        match description {
            None => self.push(key.to_string(), "a definition needs a `description`".into()),
            Some(text) if text.trim().is_empty() => {
                self.push(format!("{key}.description"), "the value is empty".into())
            }
            Some(text) if text.contains('\n') => self.push(
                format!("{key}.description"),
                "the description is one line".into(),
            ),
            Some(_) => {}
        }
    }

    fn into_inner(self) -> Vec<(String, String)> {
        self.0
    }
}

fn command_faults(faults: &mut Faults, name: &str, entry: &CommandEntry) {
    let key = format!("commands.{name}");
    if let Err(problem) = validate_command_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    faults.description(&key, &entry.description);
    faults.exactly_one(
        &key,
        ("prompt", &entry.prompt),
        ("prompt-file", &entry.prompt_file),
    );
    let arguments = entry.arguments.clone().unwrap_or_default();
    let mut seen = BTreeSet::new();
    for (index, argument) in arguments.iter().enumerate() {
        // Lowercase only, so no argument can shadow `$ARGUMENTS`.
        if let Err(problem) = validate_argument_name(argument) {
            faults.push(format!("{key}.arguments.{index}"), problem);
        }
        if !seen.insert(argument) {
            faults.push(
                format!("{key}.arguments.{index}"),
                format!("`{argument}` is named twice"),
            );
        }
    }
    if arguments.len() > 9 {
        faults.push(
            format!("{key}.arguments"),
            "at most nine arguments can be named (`$1` to `$9`)".into(),
        );
    }
    if let Some(prompt) = &entry.prompt {
        if let Err(problem) = analyse_template(prompt, &arguments) {
            faults.push(format!("{key}.prompt"), problem);
        }
    }
    if let Some(subagent) = &entry.subagent {
        if let Err(problem) = validate_item_name(subagent) {
            faults.push(format!("{key}.subagent"), problem);
        }
    }
    if let Some(model) = &entry.model {
        faults.nonempty(&format!("{key}.model"), model);
    }
    faults.agents(&key, &entry.agents);
}

fn rule_faults(faults: &mut Faults, name: &str, entry: &RuleEntry) {
    let key = format!("rules.{name}");
    if let Err(problem) = validate_item_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    faults.exactly_one(&key, ("text", &entry.text), ("file", &entry.file));
    let apply = entry.apply.unwrap_or(RuleApply::Always);
    match (&entry.paths, apply) {
        (None, RuleApply::Paths) => faults.push(
            format!("{key}.paths"),
            "`apply = \"paths\"` needs `paths`".into(),
        ),
        (Some(paths), RuleApply::Paths) => {
            if paths.is_empty() {
                faults.push(format!("{key}.paths"), "`paths` is empty".into());
            }
            for (index, path) in paths.iter().enumerate() {
                if let Err(problem) = validate_workspace_relative(path) {
                    faults.push(format!("{key}.paths.{index}"), problem);
                }
            }
        }
        (Some(_), _) => faults.push(
            format!("{key}.paths"),
            "`paths` applies only with `apply = \"paths\"`".into(),
        ),
        (None, _) => {}
    }
    if matches!(apply, RuleApply::ModelDecision | RuleApply::Manual) {
        faults.description(&key, &entry.description);
    }
    faults.agents(&key, &entry.agents);
}

fn skill_faults(faults: &mut Faults, name: &str, entry: &SkillEntry) {
    let key = format!("skills.{name}");
    if let Err(problem) = validate_item_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    match &entry.path {
        None => faults.push(key, "a definition needs a `path`".into()),
        Some(path) => faults.nonempty(&format!("{key}.path"), path),
    }
}

fn mcp_server_faults(faults: &mut Faults, name: &str, entry: &McpServerEntry) {
    let key = format!("mcp-servers.{name}");
    if let Err(problem) = validate_item_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    match entry.transport {
        None => faults.push(key.clone(), "a definition needs a `type`".into()),
        Some(McpTransport::Stdio | McpTransport::Local) => {
            match &entry.command {
                None => faults.push(key.clone(), "a `stdio` server needs a `command`".into()),
                Some(command) => faults.nonempty(&format!("{key}.command"), command),
            }
            if entry.url.is_some() || entry.headers.is_some() {
                faults.push(
                    key.clone(),
                    "`url` and `headers` belong to `http` and `sse` servers".into(),
                );
            }
        }
        Some(McpTransport::Http | McpTransport::Sse) => {
            match &entry.url {
                None => faults.push(
                    key.clone(),
                    "an `http` or `sse` server needs a `url`".into(),
                ),
                Some(url) if !(url.starts_with("https://") || url.starts_with("http://")) => faults
                    .push(
                        format!("{key}.url"),
                        "the URL's scheme is `http` or `https`".into(),
                    ),
                Some(_) => {}
            }
            if entry.command.is_some() || entry.args.is_some() {
                faults.push(
                    key.clone(),
                    "`command` and `args` belong to `stdio` servers".into(),
                );
            }
        }
    }
    for variable in entry.env.iter().flat_map(|env| env.keys()) {
        if let Err(problem) = validate_env_name(variable) {
            faults.push(format!("{key}.env.{variable}"), problem);
        }
    }
}

fn subagent_faults(faults: &mut Faults, name: &str, entry: &SubagentEntry) {
    let key = format!("subagents.{name}");
    if let Err(problem) = validate_item_name(name) {
        faults.push(key.clone(), problem);
    }
    if entry.is_toggle() {
        return;
    }
    faults.description(&key, &entry.description);
    faults.exactly_one(
        &key,
        ("prompt", &entry.prompt),
        ("prompt-file", &entry.prompt_file),
    );
    for (list, tools) in [
        ("tools", &entry.tools),
        ("disallowed-tools", &entry.disallowed_tools),
    ] {
        for (index, tool) in tools.iter().flatten().enumerate() {
            if let Err(problem) = parse_neutral_tool(tool) {
                faults.push(format!("{key}.{list}.{index}"), problem);
            }
        }
    }
    if entry.max_turns == Some(0) {
        faults.push(
            format!("{key}.max-turns"),
            "the turn limit is at least 1".into(),
        );
    }
    for (list, names) in [
        ("skills", &entry.skills),
        ("mcp-servers", &entry.mcp_servers),
    ] {
        for (index, item) in names.iter().flatten().enumerate() {
            if let Err(problem) = validate_item_name(item) {
                faults.push(format!("{key}.{list}.{index}"), problem);
            }
        }
    }
    if let Some(model) = &entry.model {
        faults.nonempty(&format!("{key}.model"), model);
    }
    faults.agents(&key, &entry.agents);
}

fn hook_faults(faults: &mut Faults, hooks: &[HookEntry]) {
    let mut ids = BTreeSet::new();
    for (index, entry) in hooks.iter().enumerate() {
        let key = format!("hooks.{index}");
        if let Some(id) = &entry.id {
            if let Err(problem) = validate_hook_id(id) {
                faults.push(format!("{key}.id"), problem);
            }
            if !ids.insert(id.clone()) {
                faults.push(
                    format!("{key}.id"),
                    format!("`{id}` is the id of another entry in this layer"),
                );
            }
        }
        if entry.is_toggle() {
            if entry.id.is_none() {
                faults.push(
                    key,
                    "an entry that only sets `enabled` needs the `id` of the entry it changes"
                        .into(),
                );
            }
            continue;
        }
        let Some(event) = entry.event else {
            faults.push(key.clone(), "a hook needs an `event`".into());
            continue;
        };
        match &entry.command {
            None => faults.push(key.clone(), "a hook needs a `command`".into()),
            Some(command) if super::hook_command_is_empty(command) => {
                faults.push(format!("{key}.command"), "the command is empty".into())
            }
            Some(_) => {}
        }
        if let Some(matcher) = &entry.matcher {
            if !event.is_tool_event() {
                faults.push(
                    format!("{key}.matcher"),
                    "a matcher applies only to the tool events (pre-tool-use, post-tool-use, \
                     post-tool-use-failure, permission-request)"
                        .into(),
                );
            } else if let Err(problem) = validate_hook_matcher(matcher) {
                faults.push(format!("{key}.matcher"), problem);
            }
        }
        if entry.timeout_secs == Some(0) {
            faults.push(
                format!("{key}.timeout-secs"),
                "the timeout is at least 1 second".into(),
            );
        }
        faults.agents(&key, &entry.agents);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_folder_name_is_one_part_of_a_path() {
        let longest = "a".repeat(MAX_NAME_PART_LEN);
        for name in [
            "review",
            "Repo_Skill-2",
            "v1.2",
            "console",
            "com10",
            &longest,
        ] {
            assert_eq!(validate_folder_name(name), Ok(()), "{name}");
        }
        let longer = "a".repeat(MAX_NAME_PART_LEN + 1);
        let valid: Vec<_> = [
            "",
            ".",
            "..",
            ".hidden",
            "-review",
            "_review",
            "review.",
            "review ",
            "my review",
            "a/b",
            "a\\b",
            "/review",
            "C:review",
            "review:stream",
            "r\u{e9}view",
            "re\u{202e}view",
            "re\u{200b}view",
            "re\nview",
            "re\0view",
            "nul",
            "CON.md",
            "Com1",
            "lpt9.txt",
            &longer,
        ]
        .into_iter()
        .filter(|name| validate_folder_name(name).is_ok())
        .collect();
        assert!(valid.is_empty(), "{valid:?}");
    }

    #[test]
    fn template_feature_sets() {
        let analysis = analyse_template("Review $file. Focus: $focus.", &args(&["file", "focus"]))
            .expect("valid");
        assert_eq!(
            analysis.features,
            TemplateFeatures {
                positional: true,
                ..Default::default()
            }
        );
        assert_eq!(analysis.max_position, 2);

        let analysis = analyse_template(
            "Summarise:\n!{git log --oneline origin/agents..HEAD}\n@{docs/x.md} $ARGUMENTS",
            &[],
        )
        .expect("valid");
        assert!(analysis.features.shell && analysis.features.file && analysis.features.arguments);
        assert!(!analysis.features.positional);
        assert_eq!(
            analysis.shell_commands,
            ["git log --oneline origin/agents..HEAD"]
        );
        assert_eq!(analysis.file_paths, ["docs/x.md"]);

        let plain = analyse_template("No placeholders, costs $$5.", &[]).expect("valid");
        assert!(plain.features.is_empty());
    }

    #[test]
    fn template_refusals() {
        for (template, needle) in [
            ("Review $file", "unknown placeholder `$file`"),
            ("Review $Focus", "unknown placeholder `$Focus`"),
            ("$0", "`$0` is not a placeholder"),
            ("$10", "`$10` is not a placeholder"),
            ("costs $ 5", "lone `$`"),
            ("end $", "lone `$`"),
            ("!{git status", "unbalanced `!{`"),
            ("!{awk '{print}' f", "unbalanced `!{`"),
            ("@{README.md", "unbalanced `@{`"),
            ("!{   }", "empty `!{}`"),
            ("@{/etc/passwd}", "not relative"),
            ("@{../secret}", "leaves the workspace"),
            ("!{echo $1 $nope_named}", ""),
        ] {
            let result = analyse_template(template, &[]);
            if needle.is_empty() {
                assert!(result.is_ok(), "{template}: {result:?}");
            } else {
                let error = result.expect_err(template);
                assert!(error.contains(needle), "{template}: {error}");
            }
        }
        // Inside a shell block the shell's own variables pass through, and
        // nested braces balance.
        let analysis = analyse_template("!{awk '{print $NF}' $HOME/x} and $1", &[]).expect("valid");
        assert!(analysis.features.shell && analysis.features.positional);
    }

    #[test]
    fn names() {
        for good in ["review", "git:commit", "a-1", &"x".repeat(64)] {
            assert!(validate_command_name(good).is_ok(), "{good}");
        }
        for bad in [
            "Review",
            "",
            "git:",
            ":x",
            "a_b",
            "a.b",
            &"x".repeat(65),
            "a b",
        ] {
            assert!(validate_command_name(bad).is_err(), "{bad}");
        }
        assert!(validate_item_name("git:commit").is_err());
        assert!(validate_argument_name("file_2").is_ok());
        for bad in ["2file", "File", "", "a-b"] {
            assert!(validate_argument_name(bad).is_err(), "{bad}");
        }
        assert!(validate_env_name("_A1").is_ok());
        assert!(validate_env_name("1A").is_err());
        assert!(validate_agent_name("claude").is_ok());
        assert!(validate_agent_name("cursor-cli").is_ok());
        assert!(validate_agent_name("not-an-agent").is_err());
    }

    #[test]
    fn rules_and_tools() {
        for good in [
            "shell(git push*)",
            "shell(echo (a) b)",
            "read(**/.env)",
            "edit",
            "web-fetch(domain:*.example.com)",
            "mcp:github",
            "mcp:github:create_issue",
            "todo",
        ] {
            assert!(parse_permission_rule(good).is_ok(), "{good}");
        }
        for (bad, needle) in [
            ("Bash(git status)", "not a neutral tool name"),
            ("search(*.rs)", "takes no pattern"),
            ("shell()", "empty pattern"),
            ("shell(git", "ending in `)`"),
            ("web-fetch(example.com)", "domain:"),
            ("mcp:github:x(y)", "MCP tool a pattern"),
            ("mcp:GitHub", "MCP server name"),
        ] {
            let error = parse_permission_rule(bad).expect_err(bad);
            assert!(error.contains(needle), "{bad}: {error}");
        }
        for good in ["*", "edit", "web-*", "mcp:github:*", "mcp:*"] {
            assert!(validate_hook_matcher(good).is_ok(), "{good}");
        }
        for bad in ["Bash", "edti*", ""] {
            assert!(validate_hook_matcher(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn section_level_faults_name_their_keys() {
        let section: AgentConfigSection = toml::from_str(
            r#"
[commands.review]
description = "x"
prompt = "a"
prompt-file = "b"

[commands.off]
enabled = false

[rules.r]
text = "t"
apply = "paths"

[rules.m]
file = "m.md"
apply = "manual"

[skills.s]
required = true

[mcp-servers.web]
type = "http"
command = "x"
url = "ftp://x"

[subagents.sa]
description = "d"
prompt = "p"
tools = ["Read"]
max-turns = 0

[[hooks]]
event = "stop"
matcher = "edit"
command = []

[[hooks]]
enabled = false

[permissions]
deny = ["Bash(rm)"]

[env]
"1X" = "y"
"#,
        )
        .expect("parses");
        let faults = section_faults(&section);
        let keys: Vec<&str> = faults.iter().map(|(key, _)| key.as_str()).collect();
        for expected in [
            "agent-config.commands.review",
            "agent-config.rules.r.paths",
            "agent-config.rules.m",
            "agent-config.skills.s",
            "agent-config.mcp-servers.web",
            "agent-config.mcp-servers.web.url",
            "agent-config.subagents.sa.tools.0",
            "agent-config.subagents.sa.max-turns",
            "agent-config.hooks.0.command",
            "agent-config.hooks.0.matcher",
            "agent-config.hooks.1",
            "agent-config.permissions.deny.0",
            "agent-config.env.1X",
        ] {
            assert!(
                keys.contains(&expected),
                "{expected} missing from {faults:#?}"
            );
        }
        assert!(
            !keys.iter().any(|key| key.starts_with("agent-config.commands.off")),
            "a toggle needs no definition: {faults:#?}"
        );
    }
}
