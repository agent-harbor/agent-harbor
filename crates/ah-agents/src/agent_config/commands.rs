// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Commands: user-defined slash commands, translated into each agent's native
//! form (`specs/Shared-Agent-Configuration/Commands.md`).
//!
//! Three parts:
//!
//! - **The template translator** ([`translate_template`]): the neutral
//!   template language (`$ARGUMENTS`, `$1`…`$9`, `$<name>`, `$$`, `!{…}`,
//!   `@{…}`) into one agent's [`TemplateDialect`]. A template is delivered only when
//!   the agent supports its whole feature set; a placeholder the dialect
//!   cannot spell is a [`Missing`] feature, never text left untranslated.
//! - **The native form**: whether the agent hosts commands, which template
//!   features work, the file a command becomes ([`CommandFile`]) and its
//!   template dialect are read from the Agent Capability Model's
//!   configuration facet ([`ah_scenario_format::agent_question::config_facet`]),
//!   the only source of support (SAC-AREQ5). This module renders a form
//!   ([`render`]) and knows its locations under the three delivery rules
//!   ([`command_sites`]).
//! - **The emitter** ([`Commands`]): collects the configuration's and the
//!   Extensions' commands, applies shadowing and agent filters, reads
//!   `prompt-file` templates, renders the native file ([`render`]) and places
//!   it.

use std::fmt::Write as _;
use std::path::PathBuf;

use ah_config_types::agent_config::ConsentQuery;
use ah_config_types::agent_config::validate::{TemplateFeatures, analyse_template};
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{
    COMMAND_HEADLESS, COMMANDS, ConfigFacet, ConfigSupport, NativeForm, shadowing_built_in_command,
};
pub use ah_scenario_format::agent_question::config_facet::{CommandFile, TemplateDialect};

use super::delivery::{DeliveryPlanner, LaunchSite, NativeSites};
use super::model_tiers::{ModelChoice, ModelTiers, TierUse, unresolved_tier_loss};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{
    AgentConfigInputs, ConceptEmitter, ItemSource, NamedItem, TargetAgent, applies_to,
    read_file_reference, shadow,
};

// ---------------------------------------------------------------------------
// The neutral command
// ---------------------------------------------------------------------------

/// Where a command's template is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateSource {
    /// Inline text (`prompt`).
    Inline(String),
    /// A file reference (`prompt-file`), read at launch.
    File(String),
}

/// One command, from the configuration section or an Extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandItem {
    /// The name (`review`, `git:summary`).
    pub name: String,
    /// The one-line description.
    pub description: String,
    /// The template.
    pub template: TemplateSource,
    /// The argument hint.
    pub argument_hint: Option<String>,
    /// The positional argument names.
    pub arguments: Vec<String>,
    /// The model to run it on.
    pub model: Option<String>,
    /// The subagent to run it in.
    pub subagent: Option<String>,
    /// The agents it is for (`None`: every agent).
    pub agents: Option<Vec<String>>,
    /// Whether the launch fails when it cannot be delivered.
    pub required: bool,
    /// Where it came from.
    pub source: ItemSource,
}

impl NamedItem for CommandItem {
    fn item_name(&self) -> &str {
        &self.name
    }

    fn source(&self) -> &ItemSource {
        &self.source
    }
}

/// The commands of a launch, configuration first, then each Extension's in
/// resolution order (the order [`super::shadow`] relies on).
pub fn collect(inputs: &AgentConfigInputs<'_>) -> Vec<CommandItem> {
    let mut items = Vec::new();
    for (name, resolved) in &inputs.resolution.commands {
        let entry = &resolved.entry;
        let template = match (&entry.prompt, &entry.prompt_file) {
            (Some(prompt), _) => TemplateSource::Inline(prompt.clone()),
            (None, Some(file)) => TemplateSource::File(file.clone()),
            // The validator refuses a definition with neither; keep the item
            // so the report says so rather than dropping it.
            (None, None) => TemplateSource::Inline(String::new()),
        };
        items.push(CommandItem {
            name: name.clone(),
            description: entry.description.clone().unwrap_or_default(),
            template,
            argument_hint: entry.argument_hint.clone(),
            arguments: entry.arguments.clone().unwrap_or_default(),
            model: entry.model.clone(),
            subagent: entry.subagent.clone(),
            agents: entry.agents.clone(),
            required: entry.required == Some(true),
            source: ItemSource::Config(resolved.defined_by.clone()),
        });
    }
    for extension in &inputs.extensions {
        for piece in &extension.manifest.commands {
            let template = match (&piece.prompt, &piece.prompt_file) {
                (Some(prompt), _) => TemplateSource::Inline(prompt.clone()),
                (None, Some(file)) => TemplateSource::File(file.clone()),
                (None, None) => TemplateSource::Inline(String::new()),
            };
            items.push(CommandItem {
                name: piece.name.clone(),
                description: piece.description.clone(),
                template,
                argument_hint: piece.argument_hint.clone(),
                arguments: piece.arguments.clone(),
                model: piece.model.clone(),
                subagent: piece.subagent.clone(),
                agents: (!piece.agents.is_empty()).then(|| piece.agents.clone()),
                required: piece.required,
                source: ItemSource::Extension {
                    name: extension.name.to_string(),
                    dir: extension.dir.to_path_buf(),
                },
            });
        }
    }
    items
}

// ---------------------------------------------------------------------------
// The template translator
// ---------------------------------------------------------------------------

/// A neutral template, tokenized. Built only from a template
/// [`analyse_template`] accepted, so every token is well-formed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Text(String),
    /// `$$`.
    LiteralDollar,
    /// `$ARGUMENTS`.
    Arguments,
    /// `$1`…`$9`, or a named argument, 1-based.
    Position(usize),
    /// `!{…}`.
    Shell(Vec<Token>),
    /// `@{…}`.
    File(Vec<Token>),
}

/// Tokenize `text`. `inner` is true inside `!{…}`/`@{…}`, where `!{`/`@{` are
/// text and (inside a shell block) any other `$` is the shell's.
fn tokenize(text: &str, arguments: &[String], inner: bool) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    let flush = |plain: &mut String, tokens: &mut Vec<Token>| {
        if !plain.is_empty() {
            tokens.push(Token::Text(std::mem::take(plain)));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '$' {
            match chars.get(i + 1) {
                Some('$') => {
                    flush(&mut plain, &mut tokens);
                    tokens.push(Token::LiteralDollar);
                    i += 2;
                    continue;
                }
                Some(d) if d.is_ascii_digit() => {
                    let digits: String =
                        chars[i + 1..].iter().take_while(|c| c.is_ascii_digit()).collect();
                    if digits.len() == 1 && digits != "0" {
                        flush(&mut plain, &mut tokens);
                        tokens.push(Token::Position(digits.parse().unwrap_or(1)));
                        i += 2;
                        continue;
                    }
                    plain.push('$');
                    plain.push_str(&digits);
                    i += 1 + digits.len();
                    continue;
                }
                Some(a) if a.is_ascii_alphabetic() || *a == '_' => {
                    let identifier: String = chars[i + 1..]
                        .iter()
                        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                        .collect();
                    let next = i + 1 + identifier.chars().count();
                    if identifier == "ARGUMENTS" {
                        flush(&mut plain, &mut tokens);
                        tokens.push(Token::Arguments);
                    } else if let Some(index) = arguments.iter().position(|n| *n == identifier) {
                        flush(&mut plain, &mut tokens);
                        tokens.push(Token::Position(index + 1));
                    } else {
                        plain.push('$');
                        plain.push_str(&identifier);
                    }
                    i = next;
                    continue;
                }
                _ => {
                    plain.push('$');
                    i += 1;
                    continue;
                }
            }
        }
        if !inner && (c == '!' || c == '@') && chars.get(i + 1) == Some(&'{') {
            if let Some((body, next)) = block(&chars, i + 2) {
                flush(&mut plain, &mut tokens);
                let inner_tokens = tokenize(&body, arguments, true);
                tokens.push(if c == '!' {
                    Token::Shell(inner_tokens)
                } else {
                    Token::File(inner_tokens)
                });
                i = next;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut tokens);
    tokens
}

/// The body of a `{`-opened block starting at `start`, braces balanced, and
/// the index after its `}` (the validator's rule).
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

/// A placeholder kind a dialect cannot spell, or text it would misread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// The feature (`positional`, `shell`, `file`, `arguments`, `literal`).
    pub feature: &'static str,
    /// Why.
    pub detail: String,
}

impl Missing {
    fn new(feature: &'static str, detail: impl Into<String>) -> Self {
        Self {
            feature,
            detail: detail.into(),
        }
    }
}

/// A translated template and, for Goose, the parameter names it uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Translated {
    /// The native template text.
    pub text: String,
    /// Goose's recipe parameters, in order.
    pub parameters: Vec<String>,
}

/// Translate a neutral template (already accepted by [`analyse_template`])
/// into `dialect`.
pub fn translate_template(
    template: &str,
    arguments: &[String],
    dialect: TemplateDialect,
) -> Result<Translated, Missing> {
    let tokens = tokenize(template, arguments, false);
    let mut out = Translated {
        text: String::new(),
        parameters: Vec::new(),
    };
    render_tokens(&tokens, arguments, dialect, Context::Template, &mut out)?;
    check_text_hazards(&tokens, dialect)?;
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Template,
    Shell,
    File,
}

fn render_tokens(
    tokens: &[Token],
    arguments: &[String],
    dialect: TemplateDialect,
    context: Context,
    out: &mut Translated,
) -> Result<(), Missing> {
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1);
        match token {
            Token::Text(text) => out.text.push_str(text),
            Token::LiteralDollar => render_literal_dollar(dialect, next, &mut out.text)?,
            Token::Arguments => match dialect {
                TemplateDialect::Claude
                | TemplateDialect::Codex
                | TemplateDialect::Cursor
                | TemplateDialect::OpenCode
                | TemplateDialect::Grok
                | TemplateDialect::ArgumentsOnly => out.text.push_str("$ARGUMENTS"),
                TemplateDialect::Gemini => out.text.push_str("{{args}}"),
                TemplateDialect::Goose => goose_parameter(out, "args")?,
                TemplateDialect::Verbatim => {
                    return Err(Missing::new(
                        "arguments",
                        "the agent's form takes no `$ARGUMENTS` placeholder",
                    ));
                }
            },
            Token::Position(position) => match dialect {
                TemplateDialect::Claude | TemplateDialect::Grok => {
                    let _ = write!(out.text, "${}", position - 1);
                }
                TemplateDialect::Codex => match arguments.get(position - 1) {
                    // A command that names its arguments gets Codex's named
                    // `$UPPER` placeholders, which the user passes as
                    // `NAME=value` (the prompt's argument hint says so); an
                    // unnamed position stays `$N`.
                    Some(name) => {
                        let _ = write!(out.text, "${}", name.to_ascii_uppercase());
                    }
                    None => {
                        let _ = write!(out.text, "${position}");
                    }
                },
                TemplateDialect::Cursor | TemplateDialect::OpenCode => {
                    let _ = write!(out.text, "${position}");
                }
                TemplateDialect::Goose => {
                    let name = arguments
                        .get(position - 1)
                        .cloned()
                        .unwrap_or_else(|| format!("arg{position}"));
                    goose_parameter(out, &name)?;
                }
                TemplateDialect::Gemini
                | TemplateDialect::ArgumentsOnly
                | TemplateDialect::Verbatim => {
                    return Err(Missing::new(
                        "positional",
                        "the agent has no positional argument placeholder",
                    ));
                }
            },
            Token::Shell(inner) => {
                debug_assert!(context == Context::Template);
                match dialect {
                    TemplateDialect::Gemini => {
                        out.text.push_str("!{");
                        render_tokens(inner, arguments, dialect, Context::Shell, out)?;
                        out.text.push('}');
                    }
                    TemplateDialect::Claude | TemplateDialect::OpenCode => {
                        let mut body = Translated {
                            text: String::new(),
                            parameters: Vec::new(),
                        };
                        render_tokens(inner, arguments, dialect, Context::Shell, &mut body)?;
                        if body.text.contains('`') {
                            return Err(Missing::new(
                                "shell",
                                "the shell command contains a backtick, which the agent's \
                                 !`…` form cannot hold",
                            ));
                        }
                        if dialect == TemplateDialect::Claude {
                            separate_from_previous(&mut out.text);
                        }
                        let _ = write!(out.text, "!`{}`", body.text);
                    }
                    _ => {
                        return Err(Missing::new(
                            "shell",
                            "the agent does not run shell commands in a command template",
                        ));
                    }
                }
            }
            Token::File(inner) => match dialect {
                TemplateDialect::Gemini => {
                    out.text.push_str("@{");
                    render_tokens(inner, arguments, dialect, Context::File, out)?;
                    out.text.push('}');
                }
                TemplateDialect::Claude => {
                    let mut body = Translated {
                        text: String::new(),
                        parameters: Vec::new(),
                    };
                    render_tokens(inner, arguments, dialect, Context::File, &mut body)?;
                    let path = body.text.trim();
                    if path.chars().any(char::is_whitespace) {
                        return Err(Missing::new(
                            "file",
                            "the file path contains whitespace, which the agent's `@path` form \
                             cannot hold",
                        ));
                    }
                    separate_from_previous(&mut out.text);
                    let _ = write!(out.text, "@{path}");
                    // A path ends at whitespace: keep the next text off it.
                    if matches!(next, Some(Token::Text(text)) if !text.starts_with(char::is_whitespace))
                        || matches!(next, Some(token) if !matches!(token, Token::Text(_)))
                    {
                        out.text.push(' ');
                    }
                }
                _ => {
                    return Err(Missing::new(
                        "file",
                        "the agent does not include files in a command template",
                    ));
                }
            },
        }
    }
    Ok(())
}

fn goose_parameter(out: &mut Translated, name: &str) -> Result<(), Missing> {
    if !out.parameters.iter().any(|p| p == name) {
        if !out.parameters.is_empty() {
            return Err(Missing::new(
                "positional",
                "a Goose slash command passes exactly one parameter",
            ));
        }
        out.parameters.push(name.to_string());
    }
    let _ = write!(out.text, "{{{{ {name} }}}}");
    Ok(())
}

/// A literal `$` (`$$`) in `dialect`, given what follows it.
fn render_literal_dollar(
    dialect: TemplateDialect,
    next: Option<&Token>,
    out: &mut String,
) -> Result<(), Missing> {
    match dialect {
        TemplateDialect::Codex => {
            out.push_str("$$");
            Ok(())
        }
        TemplateDialect::Gemini | TemplateDialect::Goose | TemplateDialect::Verbatim => {
            out.push('$');
            Ok(())
        }
        TemplateDialect::Claude
        | TemplateDialect::Cursor
        | TemplateDialect::OpenCode
        | TemplateDialect::Grok
        | TemplateDialect::ArgumentsOnly => {
            // No escape exists: a `$` is literal unless what follows makes it
            // a placeholder.
            let ambiguous = match next {
                Some(Token::Text(text)) => {
                    text.starts_with(|c: char| c.is_ascii_digit() || c == '{')
                        || text.starts_with("ARGUMENTS")
                }
                Some(Token::LiteralDollar) => dialect != TemplateDialect::ArgumentsOnly,
                _ => false,
            };
            if ambiguous {
                return Err(Missing::new(
                    "literal",
                    "a literal `$` before what follows it would read as a placeholder, and the \
                     agent has no escape for `$`",
                ));
            }
            out.push('$');
            Ok(())
        }
    }
}

/// Text the dialect would misread as syntax.
fn check_text_hazards(tokens: &[Token], dialect: TemplateDialect) -> Result<(), Missing> {
    let mut text = String::new();
    collect_text(tokens, &mut text);
    let hazard = match dialect {
        TemplateDialect::Gemini if text.contains("{{args}}") => Some("`{{args}}`"),
        TemplateDialect::Goose if text.contains("{{") || text.contains("{%") => {
            Some("Jinja `{{`/`{%`")
        }
        TemplateDialect::Claude | TemplateDialect::OpenCode if text.contains("!`") => {
            Some("`!` + backtick")
        }
        _ => None,
    };
    match hazard {
        Some(what) => Err(Missing::new(
            "literal",
            format!("the template's literal text contains {what}, which the agent would expand"),
        )),
        None => Ok(()),
    }
}

fn collect_text(tokens: &[Token], into: &mut String) {
    for token in tokens {
        match token {
            Token::Text(text) => into.push_str(text),
            Token::Shell(inner) | Token::File(inner) => collect_text(inner, into),
            _ => {}
        }
    }
}

/// Put a space before a `!`/`@` form unless the text already ends in
/// whitespace (or is empty): Claude Code runs `` !`cmd` `` only after
/// whitespace (measured 2026-12-04 on 2.1.322).
fn separate_from_previous(text: &mut String) {
    if text.chars().last().is_some_and(|c| !c.is_whitespace()) {
        text.push(' ');
    }
}

// ---------------------------------------------------------------------------
// Native forms
// ---------------------------------------------------------------------------

/// Where commands are delivered in one agent, under the three delivery
/// rules (Commands.md § "Native forms"). Whether a command is delivered at
/// all, which template features work, and the form and dialect it is
/// delivered as are not decided here: they are the Agent Capability Model's
/// configuration facet (`ah_scenario_format::agent_question::config_facet`,
/// `specs/Agent-Capability-Model.md` § Configuration Facet), the only source
/// of support (SAC-AREQ5).
const NO_SITES: NativeSites = NativeSites {
    launch: None,
    home: None,
    workspace: None,
};

/// The session directory Claude Code is given with `--add-dir`. Every
/// concept that delivers into it (the commands here, `agents-md`'s
/// `CLAUDE.md` in [`super::agents_md`]) names it by this constant, so the
/// launch passes one `--add-dir` for it however many concepts use it.
pub(super) const CLAUDE_ADD_DIR_NAME: &str = "claude-add-dir";

/// Claude Code's rule-1 site: a session directory named with `--add-dir`,
/// whose `.claude/commands/` Claude Code reads with bare `/<name>` names
/// (measured 2026-12-04, 2.1.322; a `--plugin-dir` plugin's commands are
/// namespaced `/<plugin>:<name>` instead).
const CLAUDE_ADD_DIR: LaunchSite = LaunchSite {
    dir: CLAUDE_ADD_DIR_NAME,
    inner: ".claude/commands",
    args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
};

/// The locations command files are written to in `agent` (Commands.md §
/// "Native forms"). An agent with no location here gets nothing delivered
/// even where the facet records a form (`no-session-private-location`).
pub fn command_sites(agent: AgentSoftware) -> NativeSites {
    let home_and_workspace = |dir| NativeSites {
        launch: None,
        home: Some(dir),
        workspace: Some(dir),
    };
    match agent {
        AgentSoftware::Claude => NativeSites {
            launch: Some(CLAUDE_ADD_DIR),
            home: Some(".claude/commands"),
            workspace: Some(".claude/commands"),
        },
        AgentSoftware::Codex => NativeSites {
            launch: None,
            home: Some(".codex/prompts"),
            workspace: None,
        },
        AgentSoftware::Gemini => home_and_workspace(".gemini/commands"),
        AgentSoftware::Qwen => home_and_workspace(".qwen/commands"),
        AgentSoftware::CursorCli => home_and_workspace(".cursor/commands"),
        // The Cursor GUI. Cursor 3.35.4 lists a command
        // `$HOME/.cursor/commands/<name>.md` (the main process's
        // `os.homedir()`; listed signed out) under "User" and a workspace
        // folder's `.cursor/commands/<name>.md` under the open workspaces, both
        // in its composer's slash menu as `/<name>` (SAC-M9, 2026-12-18,
        // `sac_m9_gui_launchers_rule3_delivery_cursor`; the facet's
        // `CURSOR_GUI_MEASURED_VERSION`). It also reads `.claude/commands` in
        // both places, recursively, `*.md` and `*.txt`. Neither
        // `--user-data-dir` nor `--extensions-dir` nor any variable moves these
        // locations: `HOME` is the only lever. The user-level one is rule 2's
        // only when the application instance runs with the launch's home
        // (`delivery::runs_with_launch_home`): `cursor -n --wait` hands the
        // window to the user's running application, so `ah cursor-gui`'s
        // commands fall back to the workspace (rule 3).
        AgentSoftware::Cursor => NativeSites {
            launch: None,
            home: Some(".cursor/commands"),
            workspace: Some(".cursor/commands"),
        },
        AgentSoftware::Opencode => NativeSites {
            launch: None,
            home: Some(".config/opencode/commands"),
            workspace: Some(".opencode/commands"),
        },
        AgentSoftware::Goose => NativeSites {
            launch: None,
            home: Some(".config/goose/recipes"),
            workspace: Some(".goose/recipes"),
        },
        AgentSoftware::Copilot => NativeSites {
            launch: None,
            home: Some(".copilot/skills"),
            workspace: None,
        },
        AgentSoftware::Amp => NativeSites {
            launch: None,
            home: Some(".config/amp/skills"),
            workspace: Some(".agents/skills"),
        },
        // `$GROK_HOME/commands`; the launcher's `GROK_HOME` is the managed
        // home's `.grok`. The workspace's `.grok/commands` loads only in a
        // folder Grok trusts, which a launch does not decide here.
        AgentSoftware::Grok => NativeSites {
            launch: None,
            home: Some(".grok/commands"),
            workspace: None,
        },
        AgentSoftware::AntiGravity => NativeSites {
            launch: None,
            home: Some(".gemini/antigravity-cli/skills"),
            workspace: Some(".agents/skills"),
        },
        // The Antigravity GUI. Antigravity 2.41.1 lists a user-level skill
        // `$HOME/.gemini/config/skills/<name>/SKILL.md` or
        // `$HOME/.agents/skills/<name>/SKILL.md` (global scope) and a
        // workspace skill `.agents/skills/<name>/SKILL.md` (local scope; it
        // shadows a user-level skill of the same name) as its `/<name>`
        // command, a file added after the start on the next query (SAC-M9,
        // macOS 26.5.1, 2026-12-16/17, through its language server's
        // `GetAllSkills`; 2.39.0 listed the workspace skill). It does not read
        // `$HOME/.gemini/skills`, `$HOME/.claude/skills` or
        // `$HOME/.gemini/antigravity/skills`; deprecated workflows come from
        // `$HOME/.gemini/config/global_workflows/`. Only `HOME` moves these
        // locations: the packaged application starts its language server with
        // a fixed argument list, and its Chromium profile holds no
        // customization path. Nothing is delivered under
        // `~/.gemini/antigravity`: present before the first start, it makes
        // the application offer to install the Antigravity IDE. The user-level one is rule 2's only when
        // the application instance runs with the launch's home
        // (`delivery::runs_with_launch_home`): `ah antigravity` reaches the
        // user's own application, so its launch home is the user's and the
        // skill falls back to the workspace (rule 3).
        AgentSoftware::Antigravity => NativeSites {
            launch: None,
            home: Some(".gemini/config/skills"),
            workspace: Some(".agents/skills"),
        },
        // ZCode's and Muse's commands live in a session plugin's `commands/`,
        // which delivery does not install; no other agent has a location.
        _ => NO_SITES,
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// A rendered native command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeCommand {
    /// The path under the form's directory.
    pub relative: PathBuf,
    /// The file's contents.
    pub contents: String,
    /// What the user types.
    pub native_name: String,
}

/// The name with `:` namespaces flattened to `-` (for forms without
/// subdirectories).
fn flat(name: &str) -> String {
    name.replace(':', "-")
}

/// The name's `:` namespaces as directories.
fn nested(name: &str, extension: &str) -> PathBuf {
    let mut path: PathBuf = name.split(':').collect();
    path.set_extension(extension);
    path
}

#[derive(serde::Serialize)]
#[serde(rename_all = "kebab-case")]
struct Frontmatter<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    description: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    argument_hint: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disable_model_invocation: Option<bool>,
    /// Claude Code: `fork` runs the command in the subagent `agent` names.
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a str>,
    /// Claude Code (with `context: fork`) and OpenCode (with `subtask`): the
    /// subagent the command runs in.
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    /// OpenCode: run the command as a subtask of `agent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    subtask: Option<bool>,
}

fn with_frontmatter(frontmatter: &Frontmatter<'_>, body: &str) -> String {
    let yaml = serde_yaml::to_string(frontmatter).unwrap_or_default();
    let mut out = format!("---\n{yaml}---\n{body}");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Render `command` (with its template already translated) in `form`.
/// `model` is the model the form carries, already resolved
/// ([`super::model_tiers::ModelTiers::resolve`]) and only where the facet records
/// the form's `model` feature ([`carries_model`]); `subagent` is the subagent
/// the command runs in, only where the facet records the form's `subagent`
/// feature.
pub fn render(
    form: CommandFile,
    command: &CommandItem,
    translated: &Translated,
    model: Option<&str>,
    subagent: Option<&str>,
) -> NativeCommand {
    let hint = command.argument_hint.as_deref();
    let body = translated.text.as_str();
    match form {
        CommandFile::ClaudeCommand => NativeCommand {
            relative: nested(&command.name, "md"),
            contents: with_frontmatter(
                &Frontmatter {
                    name: None,
                    description: &command.description,
                    argument_hint: hint,
                    model,
                    disable_model_invocation: None,
                    // Both are needed: `agent` alone runs in the main
                    // conversation (measured on 2.1.322).
                    context: subagent.map(|_| "fork"),
                    agent: subagent,
                    subtask: None,
                },
                body,
            ),
            native_name: format!("/{}", command.name),
        },
        CommandFile::CodexPrompt => {
            let named_hint = (!command.arguments.is_empty()).then(|| {
                command
                    .arguments
                    .iter()
                    .map(|name| format!("{}=<{name}>", name.to_ascii_uppercase()))
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            NativeCommand {
                relative: PathBuf::from(format!("{}.md", flat(&command.name))),
                contents: with_frontmatter(
                    &Frontmatter {
                        name: None,
                        description: &command.description,
                        argument_hint: named_hint.as_deref().or(hint),
                        model: None,
                        disable_model_invocation: None,
                        context: None,
                        agent: None,
                        subtask: None,
                    },
                    body,
                ),
                native_name: format!("/prompts:{}", flat(&command.name)),
            }
        }
        CommandFile::GeminiToml => {
            #[derive(serde::Serialize)]
            struct GeminiCommand<'a> {
                description: &'a str,
                prompt: &'a str,
            }
            let contents = toml::to_string(&GeminiCommand {
                description: &command.description,
                prompt: body,
            })
            .unwrap_or_default();
            NativeCommand {
                relative: nested(&command.name, "toml"),
                contents,
                native_name: format!("/{}", command.name),
            }
        }
        CommandFile::QwenMarkdown => NativeCommand {
            relative: nested(&command.name, "md"),
            contents: with_frontmatter(
                &Frontmatter {
                    name: None,
                    description: &command.description,
                    argument_hint: None,
                    model: None,
                    disable_model_invocation: None,
                    context: None,
                    agent: None,
                    subtask: None,
                },
                body,
            ),
            native_name: format!("/{}", command.name),
        },
        CommandFile::CursorMarkdown => {
            let mut contents = body.to_string();
            if !contents.ends_with('\n') {
                contents.push('\n');
            }
            NativeCommand {
                relative: PathBuf::from(format!("{}.md", flat(&command.name))),
                contents,
                native_name: format!("/{}", flat(&command.name)),
            }
        }
        CommandFile::OpenCodeMarkdown => {
            let mut relative: PathBuf = command.name.split(':').collect();
            relative.set_extension("md");
            NativeCommand {
                relative,
                contents: with_frontmatter(
                    &Frontmatter {
                        name: None,
                        description: &command.description,
                        argument_hint: None,
                        model,
                        disable_model_invocation: None,
                        context: None,
                        agent: subagent,
                        subtask: subagent.map(|_| true),
                    },
                    body,
                ),
                native_name: format!("/{}", command.name.replace(':', "/")),
            }
        }
        CommandFile::GooseRecipe => {
            let parameters: Vec<serde_json::Value> = translated
                .parameters
                .iter()
                .map(|key| {
                    serde_json::json!({
                        "key": key,
                        "input_type": "string",
                        "requirement": "required",
                        "description": key,
                    })
                })
                .collect();
            let recipe = serde_json::json!({
                "version": "1.0.0",
                "title": command.name,
                "description": command.description,
                "prompt": body,
                "parameters": parameters,
            });
            NativeCommand {
                relative: PathBuf::from(format!("{}.yaml", flat(&command.name))),
                contents: serde_yaml::to_string(&recipe).unwrap_or_default(),
                native_name: format!("/{}", flat(&command.name)),
            }
        }
        CommandFile::Skill { manual_only } => {
            let name = flat(&command.name);
            NativeCommand {
                relative: PathBuf::from(&name).join("SKILL.md"),
                contents: with_frontmatter(
                    &Frontmatter {
                        name: Some(&name),
                        description: &command.description,
                        argument_hint: hint,
                        model: None,
                        disable_model_invocation: manual_only.then_some(true),
                        context: None,
                        agent: None,
                        subtask: None,
                    },
                    body,
                ),
                native_name: format!("/{name}"),
            }
        }
        CommandFile::FlatMarkdown => NativeCommand {
            relative: PathBuf::from(format!("{}.md", flat(&command.name))),
            contents: with_frontmatter(
                &Frontmatter {
                    name: None,
                    description: &command.description,
                    argument_hint: hint,
                    model: None,
                    disable_model_invocation: None,
                    context: None,
                    agent: None,
                    subtask: None,
                },
                body,
            ),
            native_name: format!("/{}", flat(&command.name)),
        },
    }
}

// ---------------------------------------------------------------------------
// The emitter
// ---------------------------------------------------------------------------

/// The commands emitter.
pub struct Commands;

/// What became of one command, before it is placed.
enum Outcome {
    Render {
        native: NativeCommand,
        losses: Vec<String>,
        /// The model tier the carried model was resolved from, if any (boxed to
        /// keep the variant small).
        tier: Option<Box<TierUse>>,
    },
    Refuse {
        result: ReportResult,
        detail: String,
    },
}

/// Decide one command for `target`: read its template, check consent for a
/// file template's shell expansion, check the feature set, resolve its model
/// (a tier through `tiers`) and render.
pub fn decide(
    command: &CommandItem,
    target: &TargetAgent,
    tiers: &ModelTiers<'_>,
    consent: &dyn ah_config_types::agent_config::ConsentLookup,
) -> Result<NativeCommand, (ReportResult, String)> {
    match decide_inner(command, target, tiers, consent) {
        Outcome::Render { native, .. } => Ok(native),
        Outcome::Refuse { result, detail } => Err((result, detail)),
    }
}

fn decide_inner(
    command: &CommandItem,
    target: &TargetAgent,
    tiers: &ModelTiers<'_>,
    consent: &dyn ah_config_types::agent_config::ConsentLookup,
) -> Outcome {
    let refuse = |result, detail: String| Outcome::Refuse { result, detail };
    // Support, the native form and the dialect come from the capability model
    // alone; this module only spells a supported command and places it.
    let facet = target.facet(COMMANDS);
    let template = match &command.template {
        TemplateSource::Inline(text) => text.clone(),
        TemplateSource::File(reference) => match read_file_reference(reference, &command.source) {
            Ok((_, text)) => text,
            Err(error) => {
                return refuse(ReportResult::Unsupported, format!("prompt-file: {error}"));
            }
        },
    };
    let analysis = match analyse_template(&template, &command.arguments) {
        Ok(analysis) => analysis,
        Err(problem) => {
            return refuse(ReportResult::Unsupported, format!("template: {problem}"));
        }
    };
    // A template read from a file is classified now (README § Security): a
    // repository or workspace layer's `!{…}` needs consent for this text.
    if let (TemplateSource::File(_), ItemSource::Config(layer)) =
        (&command.template, &command.source)
    {
        if analysis.features.shell && layer.is_untrusted() {
            let query = ConsentQuery {
                key: format!("agent-config.commands.{}.prompt", command.name),
                text: template.clone(),
                scope: layer.scope.tag.to_string(),
                defined_by: layer.scope.tier,
            };
            if !consent.is_consented(&query) {
                return refuse(
                    ReportResult::Withheld,
                    "the prompt-file template runs a shell command (`!{…}`) and its layer is a \
                     repository or workspace layer: consent: NOT GRANTED — withheld until \
                     consented"
                        .to_string(),
                );
            }
        }
    }
    let mut losses = Vec::new();
    match facet.support {
        ConfigSupport::Supported => {}
        ConfigSupport::Partial(loss) => losses.push(format!("commands: {loss}")),
        ConfigSupport::Unsupported(reason) => {
            return refuse(ReportResult::Unsupported, reason.to_string());
        }
        ConfigSupport::Unverified(reason) => {
            return refuse(ReportResult::Unsupported, format!("unverified: {reason}"));
        }
    }
    let Some(NativeForm::Command { file, dialect }) = facet.native_form else {
        return refuse(
            ReportResult::Unsupported,
            "the capability model records no native command form for this agent version".into(),
        );
    };
    // A command named like one of the agent's own slash commands would never
    // run: typing its name runs the built-in (Copilot CLI 1.0.105's `/review`
    // started its code-review agent, never the skill of that name).
    let native_name = flat(&command.name);
    if shadowing_built_in_command(target.agent, &native_name) {
        return refuse(
            ReportResult::Unsupported,
            format!(
                "`/{native_name}` is one of {}'s own commands, which runs instead of a command \
                 of that name",
                target.agent.display_name()
            ),
        );
    }
    for (used, feature) in used_features(&analysis.features) {
        if !used {
            continue;
        }
        match facet.feature(feature) {
            ConfigSupport::Supported => {}
            ConfigSupport::Partial(loss) => losses.push(format!("{feature}: {loss}")),
            ConfigSupport::Unsupported(reason) => {
                return refuse(
                    ReportResult::Unsupported,
                    format!("missing feature `{feature}`: {reason}"),
                );
            }
            ConfigSupport::Unverified(reason) => {
                return refuse(
                    ReportResult::Unsupported,
                    format!("missing feature `{feature}`: unverified in this agent ({reason})"),
                );
            }
        }
    }
    let translated = match translate_template(&template, &command.arguments, dialect) {
        Ok(translated) => translated,
        Err(missing) => {
            return refuse(
                ReportResult::Unsupported,
                format!("missing feature `{}`: {}", missing.feature, missing.detail),
            );
        }
    };
    // A per-command model the form cannot carry is dropped, not refused: the
    // command still runs, on the session's model. A tier resolves through
    // `model-tiers`, else the world data (the resolver subagents use), and a
    // tier with no model for the agent version is the same kind of loss.
    let mut model = None;
    let mut tier = None;
    match tiers.resolve(command.model.as_deref()) {
        ModelChoice::Inherit => {}
        ModelChoice::UnresolvedTier { tier, reason } => {
            losses.push(unresolved_tier_loss(
                tier,
                target.agent,
                &reason,
                "the command",
            ));
        }
        ModelChoice::Model {
            model: resolved,
            tier: resolved_from,
        } => {
            match facet.feature("model") {
                ConfigSupport::Supported => {}
                ConfigSupport::Partial(loss) => losses.push(format!("model: {loss}")),
                ConfigSupport::Unsupported(reason) => losses.push(format!("model: {reason}")),
                ConfigSupport::Unverified(reason) => {
                    losses.push(format!("model: unverified in this agent ({reason})"));
                }
            }
            if carries_model(&facet) {
                model = Some(resolved);
                tier = resolved_from.map(Box::new);
            }
        }
    }
    // Running the command in a subagent, where the form has a field for it;
    // elsewhere it runs in the main conversation, with the facet's reason.
    // The subagent is named as the subagents emitter delivers it (its
    // configured name).
    let mut subagent = None;
    if let Some(name) = command.subagent.as_deref() {
        match facet.feature("subagent") {
            ConfigSupport::Supported => subagent = Some(name),
            ConfigSupport::Partial(loss) => {
                losses.push(format!("subagent: {loss}"));
                subagent = Some(name);
            }
            ConfigSupport::Unsupported(reason) => losses.push(format!(
                "subagent: {reason}; the command runs in the main conversation"
            )),
            ConfigSupport::Unverified(reason) => losses.push(format!(
                "subagent: unverified in this agent ({reason}); the command runs in the main \
                 conversation"
            )),
        }
    }
    Outcome::Render {
        native: render(file, command, &translated, model.as_deref(), subagent),
        losses,
        tier,
    }
}

/// Why a command is not delivered to a headless launch (`non_interactive`
/// is `Some(true)`) of an agent whose facet records that a headless launch
/// does not expand commands ([`COMMAND_HEADLESS`]); `None` otherwise.
fn headless_refusal(target: &TargetAgent, non_interactive: Option<bool>) -> Option<String> {
    if non_interactive != Some(true) {
        return None;
    }
    match target.facet(COMMANDS).feature(COMMAND_HEADLESS) {
        ConfigSupport::Unsupported(reason) => Some(reason.to_string()),
        _ => None,
    }
}

/// The template features a command uses, by their names in the facet.
fn used_features(used: &TemplateFeatures) -> [(bool, &'static str); 4] {
    [
        (used.arguments, "arguments"),
        (used.positional, "positional"),
        (used.shell, "shell"),
        (used.file, "file"),
    ]
}

/// Whether the recorded form carries a per-command `model` field.
pub fn carries_model(facet: &ConfigFacet) -> bool {
    facet.feature("model").delivers()
}

impl ConceptEmitter for Commands {
    fn concept(&self) -> &'static str {
        "commands"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let commands = shadow(collect(inputs), "command", "commands", report);
        let sites = command_sites(target.agent);
        let tiers = ModelTiers::new(inputs.resolution, target, delivery.launch());
        for command in commands {
            let mut line = ReportLine {
                key: command.source.key("commands", &command.name),
                kind: "command".to_string(),
                name: command.name.clone(),
                result: ReportResult::Unsupported,
                detail: String::new(),
                native_name: None,
                layer: command.source.describe(),
                required: command.required,
            };
            if !applies_to(command.agents.as_deref(), target.agent) {
                line.result = ReportResult::Ignored;
                line.detail = format!(
                    "for {} only",
                    command.agents.as_deref().unwrap_or_default().join(", ")
                );
                report.push(line);
                continue;
            }
            // A form whose agent expands commands only in its interactive
            // session (Copilot CLI): nothing is written for a headless launch,
            // and a launch of unknown mode carries the loss.
            let headless = headless_refusal(target, delivery.launch().non_interactive);
            match decide_inner(&command, target, &tiers, inputs.consent) {
                Outcome::Refuse { result, detail } => {
                    line.result = result;
                    line.detail = detail;
                }
                Outcome::Render { .. } if headless.is_some() => {
                    line.result = ReportResult::Unsupported;
                    line.detail = headless.unwrap_or_default();
                }
                Outcome::Render {
                    native,
                    mut losses,
                    tier,
                } => match delivery.place(&sites, &native.relative, native.contents.into_bytes()) {
                    Ok(placement) => {
                        if delivery.launch().non_interactive.is_none() {
                            if let ConfigSupport::Unsupported(reason) =
                                target.facet(COMMANDS).feature(COMMAND_HEADLESS)
                            {
                                losses.push(format!("in a headless launch: {reason}"));
                            }
                        }
                        if let Some(tier) = tier {
                            report.use_model_tier(&tier, format!("command {}", native.native_name));
                        }
                        line.native_name = Some(native.native_name);
                        if losses.is_empty() {
                            line.result = ReportResult::Delivered;
                            line.detail =
                                delivery.placement_detail(target.agent, &sites, &placement);
                        } else {
                            line.result = ReportResult::Partial;
                            line.detail = losses.join("; ");
                        }
                    }
                    Err(not_placed) => {
                        line.detail = not_placed.reason();
                    }
                },
            }
            report.push(line);
        }
        tiers.record_refusals(report);
    }
}

#[cfg(test)]
mod tests {
    //! The translator's edge cases, on literal templates, and the per-command
    //! decision on real files in temporary directories; nothing is mocked.
    use super::*;
    use crate::agent_config::LaunchFacts;
    use ah_config_types::agent_config::AgentConfigResolution;
    use std::path::Path;

    fn t(template: &str, arguments: &[&str], dialect: TemplateDialect) -> Result<String, Missing> {
        let arguments: Vec<String> = arguments.iter().map(|s| s.to_string()).collect();
        analyse_template(template, &arguments).expect("a valid neutral template");
        translate_template(template, &arguments, dialect).map(|t| t.text)
    }

    #[test]
    fn claude_positions_are_zero_based_and_names_become_positions() {
        assert_eq!(
            t("a $1 b $2", &[], TemplateDialect::Claude).unwrap(),
            "a $0 b $1"
        );
        assert_eq!(
            t(
                "$file then $focus",
                &["file", "focus"],
                TemplateDialect::Claude
            )
            .unwrap(),
            "$0 then $1"
        );
        assert_eq!(
            t("all: $ARGUMENTS", &[], TemplateDialect::Claude).unwrap(),
            "all: $ARGUMENTS"
        );
    }

    #[test]
    fn claude_shell_and_file_forms_are_separated_by_whitespace() {
        assert_eq!(
            t("x=!{git status}", &[], TemplateDialect::Claude).unwrap(),
            "x= !`git status`"
        );
        assert_eq!(
            t("x !{git log $1}", &[], TemplateDialect::Claude).unwrap(),
            "x !`git log $0`"
        );
        assert_eq!(
            t("see @{src/a.rs}.", &[], TemplateDialect::Claude).unwrap(),
            "see @src/a.rs ."
        );
        assert_eq!(
            t("see @{src/a.rs} now", &[], TemplateDialect::Claude).unwrap(),
            "see @src/a.rs now"
        );
        assert_eq!(
            t("!{echo `x`}", &[], TemplateDialect::Claude).unwrap_err().feature,
            "shell"
        );
        assert_eq!(
            t("@{my file.txt}", &[], TemplateDialect::Claude).unwrap_err().feature,
            "file"
        );
    }

    #[test]
    fn a_literal_dollar_is_kept_unless_it_would_become_a_placeholder() {
        assert_eq!(
            t("costs $$5", &[], TemplateDialect::Codex).unwrap(),
            "costs $$5"
        );
        assert_eq!(
            t("costs $$ total", &[], TemplateDialect::Claude).unwrap(),
            "costs $ total"
        );
        assert_eq!(
            t("costs $$5", &[], TemplateDialect::Claude).unwrap_err().feature,
            "literal"
        );
        assert_eq!(
            t("$$ARGUMENTS", &[], TemplateDialect::OpenCode).unwrap_err().feature,
            "literal"
        );
        assert_eq!(
            t("costs $$5", &[], TemplateDialect::Gemini).unwrap(),
            "costs $5"
        );
    }

    #[test]
    fn gemini_has_args_shell_and_file_but_no_positions() {
        assert_eq!(
            t(
                "Do $ARGUMENTS !{git diff $ARGUMENTS} @{README.md}",
                &[],
                TemplateDialect::Gemini
            )
            .unwrap(),
            "Do {{args}} !{git diff {{args}}} @{README.md}"
        );
        assert_eq!(
            t("Review $1", &[], TemplateDialect::Gemini).unwrap_err().feature,
            "positional"
        );
        assert_eq!(
            t("literal {{args}} $ARGUMENTS", &[], TemplateDialect::Gemini)
                .unwrap_err()
                .feature,
            "literal"
        );
    }

    #[test]
    fn codex_names_are_upper_case_and_positions_stay() {
        assert_eq!(
            t("$file / $focus", &["file", "focus"], TemplateDialect::Codex).unwrap(),
            "$FILE / $FOCUS"
        );
        assert_eq!(
            t("$1 and $2", &[], TemplateDialect::Codex).unwrap(),
            "$1 and $2"
        );
        assert_eq!(
            t("!{ls}", &[], TemplateDialect::Codex).unwrap_err().feature,
            "shell"
        );
    }

    #[test]
    fn shell_blocks_keep_the_shells_own_dollars_and_nested_braces() {
        assert_eq!(
            t("!{echo $HOME}", &[], TemplateDialect::Gemini).unwrap(),
            "!{echo $HOME}"
        );
        assert_eq!(
            t("!{awk '{print $NF}' f}", &[], TemplateDialect::OpenCode).unwrap(),
            "!`awk '{print $NF}' f`"
        );
        assert_eq!(
            t("!{echo $$}", &[], TemplateDialect::Gemini).unwrap(),
            "!{echo $}"
        );
    }

    #[test]
    fn goose_takes_exactly_one_parameter() {
        let one = translate_template("Review {{x}}", &[], TemplateDialect::Goose);
        assert_eq!(one.unwrap_err().feature, "literal");
        let args = translate_template("Do $ARGUMENTS", &[], TemplateDialect::Goose).unwrap();
        assert_eq!(args.text, "Do {{ args }}");
        assert_eq!(args.parameters, vec!["args".to_string()]);
        let named =
            translate_template("Do $file", &["file".into()], TemplateDialect::Goose).unwrap();
        assert_eq!(named.text, "Do {{ file }}");
        let two = translate_template("$1 $2", &[], TemplateDialect::Goose);
        assert_eq!(two.unwrap_err().feature, "positional");
    }

    #[test]
    fn literal_shell_syntax_in_text_is_refused_where_the_agent_would_run_it() {
        assert_eq!(
            t("type !`ls` to list", &[], TemplateDialect::Claude).unwrap_err().feature,
            "literal"
        );
        assert_eq!(
            t("type !`ls` to list", &[], TemplateDialect::Gemini).unwrap(),
            "type !`ls` to list"
        );
    }

    #[test]
    fn verbatim_forms_refuse_every_placeholder() {
        assert_eq!(t("plain", &[], TemplateDialect::Verbatim).unwrap(), "plain");
        assert_eq!(
            t("$ARGUMENTS", &[], TemplateDialect::Verbatim).unwrap_err().feature,
            "arguments"
        );
    }

    #[test]
    fn cursor_and_opencode_positions_are_one_based_and_grok_zero_based() {
        assert_eq!(
            t("$1 then $file", &["file"], TemplateDialect::Cursor).unwrap(),
            "$1 then $1"
        );
        assert_eq!(t("$2", &[], TemplateDialect::OpenCode).unwrap(), "$2");
        assert_eq!(
            t("$1 $2 $ARGUMENTS", &[], TemplateDialect::Grok).unwrap(),
            "$0 $1 $ARGUMENTS"
        );
        assert_eq!(
            t("!{ls}", &[], TemplateDialect::Grok).unwrap_err().feature,
            "shell"
        );
        assert_eq!(
            t("@{a.rs}", &[], TemplateDialect::Cursor).unwrap_err().feature,
            "file"
        );
        assert_eq!(
            t("@{a.rs}", &[], TemplateDialect::OpenCode).unwrap_err().feature,
            "file"
        );
    }

    fn command(template: TemplateSource, source: ItemSource) -> CommandItem {
        CommandItem {
            name: "sum".into(),
            description: "d".into(),
            template,
            argument_hint: None,
            arguments: Vec::new(),
            model: None,
            subagent: None,
            agents: None,
            required: false,
            source,
        }
    }

    fn layer(
        tag: &'static str,
        tier: ah_config_types::policy_floor::ConfigScopeTier,
        origin: &Path,
    ) -> ItemSource {
        ItemSource::Config(ah_config_types::agent_config::LayerRef {
            scope: ah_config_types::policy_floor::ScopeRef::new(tag, tier),
            origin: Some(origin.display().to_string()),
        })
    }

    /// The launched agent at the version its command facet was measured on.
    fn target(agent: AgentSoftware) -> TargetAgent {
        let version = match agent {
            AgentSoftware::Claude => "2.1.322 (Claude Code)",
            AgentSoftware::Gemini => "0.68.0",
            AgentSoftware::Opencode => "1.19.5",
            AgentSoftware::CursorCli => "2026.11.10-731fb78",
            AgentSoftware::Grok => "1.0.77",
            _ => "0.0.0",
        };
        TargetAgent::new(agent, Some(version.to_string()))
    }

    /// A repository layer's `prompt-file` that runs a shell command is
    /// classified when read: withheld without consent for its text, rendered
    /// with it. A user layer's needs none.
    #[test]
    fn a_repository_prompt_file_with_shell_needs_consent_for_its_text() {
        use ah_config_types::policy_floor::ConfigScopeTier;
        use std::collections::HashSet;

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "").unwrap();
        std::fs::write(dir.path().join("sum.md"), "Sum: !{git log -1}\n").unwrap();
        let file = TemplateSource::File("sum.md".into());
        let repo = command(
            file.clone(),
            layer("repo", ConfigScopeTier::Untrusted, &config),
        );
        let none: HashSet<ConsentQuery> = HashSet::new();
        let no_config = AgentConfigResolution::default();
        let gemini = target(AgentSoftware::Gemini);
        let no_tiers = ModelTiers::new(&no_config, &gemini, &LaunchFacts::default());
        let (result, detail) = decide(&repo, &gemini, &no_tiers, &none).unwrap_err();
        assert_eq!(result, ReportResult::Withheld, "{detail}");
        let granted = HashSet::from([ConsentQuery {
            key: "agent-config.commands.sum.prompt".into(),
            text: "Sum: !{git log -1}\n".into(),
            scope: "repo".into(),
            defined_by: ConfigScopeTier::Untrusted,
        }]);
        let native = decide(&repo, &gemini, &no_tiers, &granted).unwrap();
        assert!(
            native.contents.contains("!{git log -1}"),
            "{}",
            native.contents
        );
        // Consent binds the text: a changed file is withheld again.
        std::fs::write(dir.path().join("sum.md"), "Sum: !{git log -2}\n").unwrap();
        let (result, _) = decide(&repo, &gemini, &no_tiers, &granted).unwrap_err();
        assert_eq!(result, ReportResult::Withheld);
        let user = command(file, layer("user", ConfigScopeTier::Configured, &config));
        assert!(decide(&user, &gemini, &no_tiers, &none).is_ok());
        // A missing file is reported, not dropped.
        let missing = command(
            TemplateSource::File("absent.md".into()),
            layer("user", ConfigScopeTier::Configured, &config),
        );
        let (result, detail) = decide(&missing, &gemini, &no_tiers, &none).unwrap_err();
        assert_eq!(result, ReportResult::Unsupported);
        assert!(detail.starts_with("prompt-file:"), "{detail}");
    }

    /// `model` rides the native form where it has a field and is a `partial`
    /// loss elsewhere; a tier resolves through `model-tiers` (the resolver
    /// subagents use) and a tier with no model for the agent is a `partial`
    /// loss; `subagent` likewise rides the forms that have a field for it.
    #[test]
    fn model_and_subagent_losses_are_partial() {
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
        use ah_config_types::sandbox_profiles::ConfigLayerView;

        let dir = tempfile::tempdir().unwrap();
        let mut item = command(
            TemplateSource::Inline("Do $ARGUMENTS".into()),
            layer("user", ConfigScopeTier::Configured, dir.path()),
        );
        let tiers = ah_config_types::agent_config::resolve_agent_config(
            &[ConfigLayerView {
                scope: ScopeRef::new("user", ConfigScopeTier::Configured),
                origin: None,
                document: serde_json::json!({
                    "agent-config": { "model-tiers": { "fast": { "claude": "haiku" } } }
                }),
            }],
            SessionPolicy::UNRESTRICTED,
            &ah_config_types::agent_config::NoConsent,
        );
        let consent = std::collections::HashSet::<ConsentQuery>::new();
        let decide_for = |item: &CommandItem, agent| {
            let target = target(agent);
            let resolver = ModelTiers::new(&tiers, &target, &LaunchFacts::default());
            match decide_inner(item, &target, &resolver, &consent) {
                Outcome::Render {
                    native,
                    losses,
                    tier,
                } => (native, losses, tier.map(|used| used.tier)),
                Outcome::Refuse { detail, .. } => panic!("{agent:?} hosts it: {detail}"),
            }
        };

        item.model = Some("fast".into());
        let (native, losses, tier) = decide_for(&item, AgentSoftware::Claude);
        assert!(losses.is_empty(), "{losses:?}");
        assert_eq!(tier, Some(ah_world_data::ModelTier::Fast));
        assert!(
            native.contents.contains("model: haiku"),
            "{}",
            native.contents
        );
        // OpenCode carries a model, but the tier has none for it.
        let (native, losses, tier) = decide_for(&item, AgentSoftware::Opencode);
        assert_eq!(tier, None);
        assert!(
            losses
                .iter()
                .any(|loss| loss.contains("the `fast` tier has no model for opencode")),
            "{losses:?}"
        );
        assert!(!native.contents.contains("model:"), "{}", native.contents);
        // Gemini's form has no model field.
        let (native, losses, _) = decide_for(&item, AgentSoftware::Gemini);
        assert!(
            losses.iter().any(|loss| loss.starts_with("model:")),
            "{losses:?}"
        );
        assert!(!native.contents.contains("haiku"), "{}", native.contents);
        // An exact model passes through.
        item.model = Some("claude-opus-4-1".into());
        let (native, losses, tier) = decide_for(&item, AgentSoftware::Claude);
        assert!(losses.is_empty() && tier.is_none(), "{losses:?}");
        assert!(
            native.contents.contains("model: claude-opus-4-1"),
            "{}",
            native.contents
        );

        // `subagent` rides the forms that run a command in a subagent
        // (Claude Code `context: fork` + `agent`, OpenCode `agent` +
        // `subtask`) and is a `partial` loss elsewhere.
        item.model = None;
        item.subagent = Some("reviewer".into());
        let (native, losses, _) = decide_for(&item, AgentSoftware::Claude);
        assert!(losses.is_empty(), "{losses:?}");
        assert!(
            native.contents.contains("context: fork\nagent: reviewer\n"),
            "{}",
            native.contents
        );
        let (native, losses, _) = decide_for(&item, AgentSoftware::Opencode);
        assert!(losses.is_empty(), "{losses:?}");
        assert!(
            native.contents.contains("agent: reviewer\nsubtask: true\n"),
            "{}",
            native.contents
        );
        let (native, losses, _) = decide_for(&item, AgentSoftware::Gemini);
        assert!(
            losses.iter().any(|loss| loss.starts_with("subagent:")
                && loss.ends_with("the command runs in the main conversation")),
            "{losses:?}"
        );
        assert!(!native.contents.contains("reviewer"), "{}", native.contents);
    }

    /// Namespaces: nested where the agent reads subdirectories, flattened
    /// where it does not, `/`-separated for OpenCode.
    #[test]
    fn namespaced_names_follow_each_agents_form() {
        use ah_config_types::policy_floor::ConfigScopeTier;

        let dir = tempfile::tempdir().unwrap();
        let mut item = command(
            TemplateSource::Inline("Do $ARGUMENTS".into()),
            layer("user", ConfigScopeTier::Configured, dir.path()),
        );
        item.name = "git:summary".into();
        let consent = std::collections::HashSet::<ConsentQuery>::new();
        let expect = [
            (AgentSoftware::Claude, "git/summary.md", "/git:summary"),
            (AgentSoftware::Gemini, "git/summary.toml", "/git:summary"),
            (AgentSoftware::Opencode, "git/summary.md", "/git/summary"),
            (AgentSoftware::CursorCli, "git-summary.md", "/git-summary"),
            (AgentSoftware::Grok, "git-summary.md", "/git-summary"),
        ];
        let no_config = AgentConfigResolution::default();
        for (agent, relative, native_name) in expect {
            let target = target(agent);
            let tiers = ModelTiers::new(&no_config, &target, &LaunchFacts::default());
            let native = decide(&item, &target, &tiers, &consent).unwrap();
            assert_eq!(native.relative, Path::new(relative), "{agent:?}");
            assert_eq!(native.native_name, native_name, "{agent:?}");
        }
    }

    /// Support is the capability model's: Codex custom prompts end at their
    /// removal, a version before it is unverified, and a measured agent's
    /// version older than its record is unverified too.
    #[test]
    fn support_is_read_from_the_capability_model() {
        use ah_config_types::policy_floor::ConfigScopeTier;

        let dir = tempfile::tempdir().unwrap();
        let item = command(
            TemplateSource::Inline("Do $ARGUMENTS".into()),
            layer("user", ConfigScopeTier::Configured, dir.path()),
        );
        let consent = std::collections::HashSet::<ConsentQuery>::new();
        let no_config = AgentConfigResolution::default();
        let at = |agent, version: &str| {
            let target = TargetAgent::new(agent, Some(version.to_string()));
            let tiers = ModelTiers::new(&no_config, &target, &LaunchFacts::default());
            decide(&item, &target, &tiers, &consent)
        };
        let (result, detail) = at(AgentSoftware::Codex, "codex-cli 0.167.1").unwrap_err();
        assert_eq!(result, ReportResult::Unsupported);
        assert!(detail.contains("removed custom prompts"), "{detail}");
        let (_, detail) = at(AgentSoftware::Codex, "codex-cli 0.117.2").unwrap_err();
        assert!(detail.starts_with("unverified:"), "{detail}");
        let (_, detail) = at(AgentSoftware::Gemini, "0.40.1").unwrap_err();
        assert!(detail.starts_with("unverified:"), "{detail}");
        assert!(at(AgentSoftware::Gemini, "0.68.0").is_ok());
        assert!(at(AgentSoftware::Gemini, "0.70.2").is_ok());
    }
}
