// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Assembles the seeded start of a Manager launched from the command line
//! (`ah manager tui --workspace <dir>`) from its workspace
//! (`specs/Manager-Agent.md` § "The seed script", "Assembly from the
//! workspace"; `FM-AREQ4`, `FM-AREQ36`).
//!
//! The result is pure data: the [`SeedScript`] the baseline's proxy plays,
//! the system prompt file's text, the tools the launch allows, the watches
//! the operator's fork arms, and the environment S and its forks inherit.
//! The same files give the same script, so every baseline built from them
//! shares one cached prefix.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_config_types::manager::{ManagerAgentConfig, ManagerSeedSandbox, ManagerSeedWatch};
use ah_domain_types::manager_feed_launch::ManagerSandbox;
use ah_domain_types::manager_seed::{
    SEED_AGENT_CLAUDE, SEED_SCRIPT_VERSION, SeedCall, SeedHandoff, SeedScript, SeedStep,
};
use anyhow::{Context, Result};
use serde_json::json;

/// The most lines one scripted Read asks for: Claude Code's Read returns at
/// most 2000 lines without a limit.
pub const READ_MAX_LINES: usize = 2000;

/// The most estimated tokens one scripted Read asks for, under Claude Code's
/// Read cap (25,000 tokens, past which the Read fails and with it the seed),
/// estimated by [`read_tokens_estimate`].
pub const READ_MAX_TOKENS: usize = 18_000;

/// A conservative token count of a Read of `lines` lines holding `bytes`
/// bytes: bytes / 2, plus one per line for the line-number prefix Claude Code
/// adds. Claude Code counted 27,461 tokens for 59,952 bytes in 574 lines of a
/// dense fleet document (2.18 bytes a token; step-0 smoke 7, 2026-12-08),
/// which the former bytes / 4 estimate read as 15,000.
pub fn read_tokens_estimate(bytes: usize, lines: usize) -> usize {
    bytes.div_ceil(2) + lines
}

/// The variables S and its forks always inherit from the launch.
pub const ALWAYS_INHERITED_ENV: &[&str] = ah_domain_types::manager_seed::ALWAYS_INHERITED_ENV;

/// The workspace's repository configuration file, the layer the seeded
/// launch reads `[manager_agent]` from.
pub const WORKSPACE_CONFIG: &str = ".agents/config.toml";

/// What the seeded launch starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedAssembly {
    /// The script the baseline's proxy plays.
    pub script: SeedScript,
    /// The system prompt file's text (`--append-system-prompt-file`).
    pub system_prompt: String,
    /// Claude Code's `--allowedTools` rules for every scripted call, so no
    /// call waits on a permission dialog.
    pub allowed_tools: Vec<String>,
    /// The watches the operator's fork arms.
    pub watches: Vec<ManagerSeedWatch>,
    /// The inherited environment, by name, of the variables that are set:
    /// the baseline's and every fork's.
    pub env: BTreeMap<String, String>,
    /// The variables only the operator's fork adds (`operator-env`), of those
    /// that are set. Never part of the launch configuration the baseline and
    /// the event forks share.
    pub operator_env: BTreeMap<String, String>,
    /// How the baseline and every fork are sandboxed (`[manager_agent.seed]
    /// sandbox`; the local sandbox with the network allowed unless it says
    /// `none`; operator ruling 2026-12-04).
    pub sandbox: ManagerSandbox,
    /// The one stored account the baseline and every fork run on
    /// (`ah manager tui --account`, or the selection policy's choice).
    /// `None`: no account is pinned.
    pub account: Option<String>,
    /// The model the baseline and every fork run (`manager.model`, as the
    /// workspace's configuration resolves it). `None`: the agent's default.
    pub model: Option<String>,
    /// Whether Claude Code may substitute another model when the baseline's
    /// or a fork's is refused (`manager.model-fallback`, as the workspace's
    /// configuration resolves it; `true` by default).
    pub model_fallback: bool,
}

/// Where the launch is. Not `Debug`: it borrows the launching environment as
/// a function.
#[derive(Clone)]
pub struct LaunchContext<'a> {
    /// The workspace root (`--workspace`), absolute.
    pub workspace: &'a Path,
    /// The launching user's home, for `~/` paths.
    pub home: &'a Path,
    /// The product's Manager role prompt.
    pub role_prompt: &'a str,
    /// The launching environment, read only for the inherited variables.
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

/// The workspace's `[manager_agent]` table from [`WORKSPACE_CONFIG`], or the
/// defaults when the file or the table is missing.
///
/// # Errors
///
/// A file that cannot be read or parsed.
pub fn read_workspace_config(workspace: &Path) -> Result<ManagerAgentConfig> {
    let path = workspace.join(WORKSPACE_CONFIG);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ManagerAgentConfig::default());
        }
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        manager_agent: ManagerAgentConfig,
    }
    let file: File =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(file.manager_agent)
}

/// `path` as the launch resolves a configured path: `~/` is `home`, a
/// relative path is under the workspace.
pub fn resolve_path(path: &str, ctx: &LaunchContext<'_>) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        ctx.home.join(rest)
    } else if path == "~" {
        ctx.home.to_path_buf()
    } else {
        ctx.workspace.join(path)
    }
}

/// The Behavior Files, in the order of `manager-behavior-paths`: a file as
/// itself, a directory as its regular files by path (recursively, hidden
/// entries skipped). A path named twice is read once, where it first
/// appears. A missing path is an error: the Manager would be told of a file
/// it cannot read.
///
/// # Errors
///
/// A configured path that does not exist or cannot be listed.
pub fn behavior_files(
    config: &ManagerAgentConfig,
    ctx: &LaunchContext<'_>,
) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for configured in &config.context.manager_behavior_paths {
        let path = resolve_path(configured, ctx);
        let meta = std::fs::metadata(&path)
            .with_context(|| format!("behaviour path {configured} ({})", path.display()))?;
        if meta.is_dir() {
            let mut found = Vec::new();
            list_files(&path, &mut found)?;
            found.sort();
            files.extend(found);
        } else {
            files.push(path);
        }
    }
    let mut seen = std::collections::HashSet::new();
    files.retain(|file| seen.insert(file.clone()));
    Ok(files)
}

fn list_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            list_files(&path, out)?;
        } else if std::fs::metadata(&path).map(|m| m.is_file()).unwrap_or(false) {
            out.push(path);
        }
    }
    Ok(())
}

/// The Read calls that read `text` (the file at `path`) whole, each under
/// [`READ_MAX_LINES`] and [`READ_MAX_TOKENS`]: one call without a range when
/// it fits, otherwise consecutive line ranges (`offset` is 1-based).
pub fn read_calls(path: &Path, text: &str) -> Vec<SeedCall> {
    let file_path = path.to_string_lossy().to_string();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if lines.len() <= READ_MAX_LINES
        && read_tokens_estimate(text.len(), lines.len()) <= READ_MAX_TOKENS
    {
        return vec![SeedCall {
            name: "Read".into(),
            input: json!({ "file_path": file_path }),
        }];
    }
    let mut calls = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < lines.len()
            && end - start < READ_MAX_LINES
            && (end == start
                || read_tokens_estimate(bytes + lines[end].len(), end + 1 - start)
                    <= READ_MAX_TOKENS)
        {
            bytes += lines[end].len();
            end += 1;
        }
        calls.push(SeedCall {
            name: "Read".into(),
            input: json!({ "file_path": file_path, "offset": start + 1, "limit": end - start }),
        });
        start = end;
    }
    calls
}

/// The journal step's Bash command: the journal window with its cut stated.
pub fn journal_command(workspace: &Path) -> String {
    format!(
        "ah manager journal --workspace {}",
        shell_quote(&workspace.to_string_lossy())
    )
}

fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(&b))
    {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Assembles the seeded start.
///
/// # Errors
///
/// A configured file that is missing or unreadable.
pub fn assemble(config: &ManagerAgentConfig, ctx: &LaunchContext<'_>) -> Result<SeedAssembly> {
    let behavior = behavior_files(config, ctx)?;
    let journal_dir = resolve_path(&config.context.manager_journal_dir, ctx);
    let index = resolve_path(&config.context.workspace_index_path, ctx);
    let standing_state = journal_dir.join(ah_manager_agent::seed_source::STANDING_STATE);
    let journal = journal_command(ctx.workspace);

    let read = |path: &Path| -> Result<Vec<SeedCall>> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(read_calls(path, &text))
    };

    let mut steps = Vec::new();
    if !behavior.is_empty() {
        let mut calls = Vec::new();
        for file in &behavior {
            calls.extend(read(file)?);
        }
        steps.push(SeedStep {
            text: Some("I'll read my behaviour files first.".into()),
            calls,
        });
    }
    let mut journal_calls = Vec::new();
    if standing_state.is_file() {
        journal_calls.extend(read(&standing_state)?);
    }
    journal_calls.push(SeedCall {
        name: "Bash".into(),
        input: json!({
            "command": journal,
            "description": "Print the Manager Journal's current window",
        }),
    });
    steps.push(SeedStep {
        text: Some("Now the journal: the standing state, then the recent entries.".into()),
        calls: journal_calls,
    });
    if index.is_file() {
        steps.push(SeedStep {
            text: Some("And the workspace index.".into()),
            calls: read(&index)?,
        });
    }

    let watches = config.seed.watches.clone();
    let handoff = SeedHandoff {
        text: format!(
            "Seeded. The reads above were made by Agent Harbor's launcher on my \
             behalf, so I hold the current bytes of my behaviour files, the journal \
             window and the workspace index. {} I'm ready for the operator and for \
             events.",
            if watches.is_empty() {
                "I have no watches configured.".to_string()
            } else {
                format!(
                    "My watches ({}) are armed in the operator's conversation, not here.",
                    watches.iter().map(|w| w.name.as_str()).collect::<Vec<_>>().join(", ")
                )
            }
        ),
    };
    let script = SeedScript {
        version: SEED_SCRIPT_VERSION,
        agent: SEED_AGENT_CLAUDE.into(),
        steps,
        handoff,
        // Version 1's proxy refuses a script with watches: the operator's
        // fork arms them through its first message.
        watches: Vec::new(),
    }
    .validated()
    .map_err(|error| anyhow::anyhow!("the assembled seed cannot be played: {error}"))?;

    let mut system_prompt = ctx.role_prompt.trim_end().to_string();
    if let Some(extra) = &config.seed.system_prompt_path {
        let path = resolve_path(extra, ctx);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading the system prompt file {}", path.display()))?;
        system_prompt.push_str("\n\n");
        system_prompt.push_str(text.trim_end());
    }
    system_prompt.push_str(&where_things_are(
        ctx.workspace,
        &behavior,
        &journal_dir,
        &index,
        &journal,
        &watches,
    ));

    let mut allowed_tools = vec!["Read".to_string(), format!("Bash({journal})")];
    allowed_tools.dedup();

    let mut env = BTreeMap::new();
    for name in ALWAYS_INHERITED_ENV
        .iter()
        .copied()
        .chain(config.seed.inherit_env.iter().map(String::as_str))
    {
        if let Some(value) = (ctx.env)(name) {
            env.insert(name.to_string(), value);
        }
    }

    let operator_env = config
        .seed
        .operator_env
        .iter()
        .filter(|name| !env.contains_key(name.as_str()))
        .filter_map(|name| (ctx.env)(name).map(|value| (name.clone(), value)))
        .collect();

    let sandbox = match config.seed.sandbox.unwrap_or_default() {
        ManagerSeedSandbox::Local => ManagerSandbox::LocalWithNetwork,
        ManagerSeedSandbox::None => ManagerSandbox::Disabled,
    };

    Ok(SeedAssembly {
        script,
        system_prompt,
        allowed_tools,
        watches,
        env,
        operator_env,
        sandbox,
        account: None,
        model: None,
        model_fallback: true,
    })
}

/// The journal window `ah manager journal` prints: its entries, newest last,
/// after one line stating the cut. The entries are the committed ones in the
/// order the workspace root repository's history added them, then the
/// uncommitted new ones by path; the window keeps the newest that fit
/// `window_tokens` (estimated as bytes / 4), and at least the newest one.
///
/// # Errors
///
/// The workspace root repository cannot be read.
pub fn journal_window(
    workspace: &Path,
    config: &ManagerAgentConfig,
    window_tokens: usize,
) -> Result<String> {
    use ah_manager_agent::seed::JournalItem;
    let mut context = config.context.clone();
    // Only the entries are printed: the Behavior Files and the index are read
    // as files, so their history is not needed here.
    context.manager_behavior_paths.clear();
    let source =
        ah_manager_agent::seed_source::read_seed_source(workspace, &context, String::new())
            .with_context(|| format!("reading the Manager Journal of {}", workspace.display()))?;
    let entries: Vec<(&str, &str, bool)> = source
        .journal
        .iter()
        .map(|item| (item, false))
        .chain(source.uncommitted.iter().map(|item| (item, true)))
        .filter_map(|(item, uncommitted)| match item {
            JournalItem::Entry(file) => Some((file.path.as_str(), file.text.as_str(), uncommitted)),
            JournalItem::Delta(_) => None,
        })
        .collect();
    let render = |(path, text, uncommitted): &(&str, &str, bool)| {
        format!(
            "=== {path}{} ===\n{}{}",
            if *uncommitted { " (uncommitted)" } else { "" },
            text,
            if text.ends_with('\n') { "" } else { "\n" }
        )
    };
    let mut kept = 0;
    let mut bytes = 0;
    for entry in entries.iter().rev() {
        let size = render(entry).len();
        if kept > 0 && (bytes + size).div_ceil(4) > window_tokens {
            break;
        }
        bytes += size;
        kept += 1;
    }
    let total = entries.len();
    let journal_dir = workspace.join(&config.context.manager_journal_dir);
    let mut out = if kept == total {
        format!(
            "Manager Journal window: all {total} entries (about {} tokens; window {window_tokens}).\n",
            bytes.div_ceil(4)
        )
    } else {
        format!(
            "Manager Journal window: the last {kept} of {total} entries (about {} tokens; window \
             {window_tokens}). The {} older entries are files under {}/<YYYY>/<MM>/; read them \
             there when you need them.\n",
            bytes.div_ceil(4),
            total - kept,
            journal_dir.display()
        )
    };
    for entry in &entries[total - kept..] {
        out.push('\n');
        out.push_str(&render(entry));
    }
    Ok(out)
}

/// The system prompt's last part: where the Manager's files are, in this
/// workspace.
fn where_things_are(
    workspace: &Path,
    behavior: &[PathBuf],
    journal_dir: &Path,
    index: &Path,
    journal: &str,
    watches: &[ManagerSeedWatch],
) -> String {
    let mut text = format!(
        "\n\n# This Manager's workspace\n\n\
         - Workspace: {}\n\
         - Behaviour files (they define how you work; change your behaviour by \
           editing them, as they themselves say how changes are committed):\n",
        workspace.display()
    );
    for file in behavior {
        text.push_str(&format!("  - {}\n", file.display()));
    }
    text.push_str(&format!(
        "- Manager Journal: {} (`standing-state.org`, then one Org file per entry \
         under `<YYYY>/<MM>/`). Write open threads, decisions and hand-offs there, \
         as new entries: every fork of this session starts from what is committed \
         there. `{journal}` prints the current window.\n\
         - Workspace Index: {}\n",
        journal_dir.display(),
        index.display()
    ));
    if !watches.is_empty() {
        text.push_str("- Watches (armed in the operator's conversation):\n");
        for watch in watches {
            text.push_str(&format!("  - {}: `{}`", watch.name, watch.command));
            if let Some(description) = &watch.description {
                text.push_str(&format!(" ({description})"));
            }
            text.push('\n');
        }
    }
    text.push_str(
        "\nThe session starts with a seeded prefix: the reads in it were made by Agent \
         Harbor's launcher on your behalf, so you hold those files' current bytes.\n",
    );
    text
}

#[cfg(test)]
#[path = "manager_seed_assembly_tests.rs"]
mod tests;
