// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `agents-md`: every launched agent reads the workspace's `AGENTS.md`
//! (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md` § `agents-md`;
//! SAC-AREQ6, SAC-AREQ7).
//!
//! The default `agents-md = true` is planned for every local launch, whether
//! or not any layer has an `agent-config` section, and every plan gets one
//! `agent-config.instructions.agents-md` report line saying how the files
//! reach the agent.
//!
//! # The files
//!
//! The workspace's `AGENTS.md` files are the one at the repository root and
//! each one in a directory between the root and the directory the agent
//! starts in ([`chain`]), root first. Agent Harbor delivers only those that
//! are regular files inside the repository; any other is reported by path on
//! its own `agent-config.instructions.agents-md.not-read` line and never read
//! (SEC-1056).
//!
//! # The chain
//!
//! Read from the configuration facet's `instructions.agents-md` record:
//!
//! - **Native**: the record's `native` feature. `supported`: the agent reads
//!   the files itself and nothing is added. `partial(<condition>)`: the
//!   condition is checked at launch ([`native_check`]): Claude Code with no
//!   `CLAUDE.md` in the start directory or above, Gemini CLI with a settings
//!   layer whose `context.fileName` lists `AGENTS.md`, MiniMax Code with every
//!   file in the start directory. Antigravity CLI's condition (its
//!   `listExperiments` answer) is not knowable at launch: the proxy step
//!   decides it.
//! - **Configuring** (steps 1 to 3), the record's `native_form`: Gemini CLI's
//!   context file-name setting (step 1), Claude Code's `@`-import (step 2)
//!   and MiniMax Code's copy (step 3). The import and the copy are text about
//!   this workspace, so they go only where no other session reads them
//!   ([`private_site`]): never the agent's home, which every concurrent
//!   session of the agent shares (an Agent Harbor-managed home) or which is
//!   the user's own. Claude Code's is a session directory named with
//!   `--add-dir`, whose `CLAUDE.md` it reads with
//!   `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD=1`; an agent with none
//!   goes on to the next step.
//! - **Proxy** (step 4, [`proxy_step`]): the hook point the LLM API proxy's
//!   response edits fill (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`).
//!   Antigravity CLI's is the proxy turning its `enable-customization-kind-rule`
//!   flag on in the `listExperiments` answer it relays: the plan asks for it
//!   ([`DeliveryPlanner::request_experiment_flag`]), for `agents-md` here and
//!   for agy's rules and instructions in [`name_experiment_flag_route`]. The
//!   read injection for the other agents is not implemented.
//! - **Last resort** (steps 5 and 6), only where no proxy step is available:
//!   the text of the files the agent does not read, through Agent Harbor's
//!   system-prompt delivery, else in front of the first user turn, each
//!   `partial`.

use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{
    AgentsMdStep, Basis, ConfigFacet, ConfigSupport, NativeForm,
};
use ah_scenario_format::agent_question::config_facet_records::{
    AGENTS_MD_NATIVE, INSTRUCTIONS, INSTRUCTIONS_AGENTS_MD, PROXY_READ,
};

use super::delivery::{
    DeliveryContext, DeliveryPlanner, DeliveryRule, LaunchSite, NativeSites, Placement,
};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{AgentConfigInputs, LaunchFacts, TargetAgent};

/// The file name every agent's chain is about.
pub const AGENTS_MD: &str = "AGENTS.md";

/// What a copy (step 3) and the last resort (steps 5 and 6) lose: the text
/// is taken at launch, and only the start directory's ancestors are copied.
pub const COPY_LOSSES: &str = "a snapshot taken at launch (an edit during the session is not \
                               seen), and a nested AGENTS.md outside the start directory's \
                               ancestors is not included";

// ---------------------------------------------------------------------------
// The files
// ---------------------------------------------------------------------------

/// The repository root above `start`: the nearest directory, `start`
/// included, that holds a `.git` entry (a directory, or a worktree's file).
pub fn repository_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}

/// Why Agent Harbor leaves an `AGENTS.md` of the chain out (SEC-1056): the
/// phrase the report and the read errors use.
pub const NOT_A_REGULAR_FILE_INSIDE: &str = "not a regular file inside the repository";

/// The largest `AGENTS.md` Agent Harbor reads (1 MiB); a larger one is left
/// out of a copy or the last resort, with a reason.
pub const MAX_AGENTS_MD_BYTES: u64 = 1024 * 1024;

/// The workspace's `AGENTS.md` files for an agent starting in a directory
/// ([`chain`]): the ones Agent Harbor delivers, and the ones it leaves out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    /// Regular files inside the repository, root first.
    pub files: Vec<PathBuf>,
    /// Present in the chain but [`NOT_A_REGULAR_FILE_INSIDE`], root first:
    /// reported by path, never read (SEC-1056).
    pub refused: Vec<PathBuf>,
}

/// The workspace's `AGENTS.md` files for an agent starting in `start`: the
/// repository root's and each one in a directory between the root and
/// `start`, root first. Outside a repository, `start`'s own.
///
/// Agent Harbor delivers only a regular file inside the repository
/// (SEC-1056): the file itself is not a symbolic link, no directory between
/// the repository root and the file is one, the path takes no `..` step,
/// and its canonical path is under the repository root's canonical path. Any
/// other `AGENTS.md` in the chain is [`Chain::refused`]. A directory named
/// `AGENTS.md` is not part of the chain.
pub fn chain(start: &Path) -> Chain {
    let root = repository_root(start).unwrap_or_else(|| start.to_path_buf());
    let mut dirs: Vec<&Path> = start.ancestors().take_while(|dir| dir.starts_with(&root)).collect();
    dirs.reverse();
    let mut chain = Chain::default();
    for dir in dirs {
        let path = dir.join(AGENTS_MD);
        // `symlink_metadata` does not follow a link: an absent path is not
        // part of the chain, and neither is a real directory.
        match path.symlink_metadata() {
            Err(_) => continue,
            Ok(metadata) if metadata.is_dir() => continue,
            Ok(_) => {}
        }
        if is_regular_file_inside(&root, &path) {
            chain.files.push(path);
        } else {
            chain.refused.push(path);
        }
    }
    chain
}

/// The files Agent Harbor delivers for an agent starting in `start`
/// ([`chain`]'s [`Chain::files`]).
pub fn chain_files(start: &Path) -> Vec<PathBuf> {
    chain(start).files
}

/// Whether `path` is a regular file inside `root` (see [`chain`]): every
/// component below `root` is a plain name that is not a symbolic link, the
/// file is a regular file, and its canonical path is under `root`'s.
fn is_regular_file_inside(root: &Path, path: &Path) -> bool {
    use std::path::Component;
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            // `..`, `.`, a root or a prefix: the path may leave the root.
            return false;
        };
        cursor.push(name);
        match cursor.symlink_metadata() {
            Ok(metadata) if !metadata.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    let is_file = path.symlink_metadata().is_ok_and(|metadata| metadata.file_type().is_file());
    let (Ok(canonical_root), Ok(canonical_path)) = (root.canonicalize(), path.canonicalize())
    else {
        return false;
    };
    is_file && canonical_path.starts_with(&canonical_root)
}

/// The text of `path`, read only if it is still the regular file
/// [`chain`] checked: `checked` is that file's metadata, taken without
/// following a link. The file is opened without following a final link, and
/// the opened file must be the checked one (same device and inode on Unix),
/// a regular file and at most [`MAX_AGENTS_MD_BYTES`] long, so a path changed
/// between the check and the read is not read (SEC-1056). An error names the
/// path and the reason, never any content.
fn read_checked(path: &Path, checked: &std::fs::Metadata) -> Result<String, String> {
    use std::io::Read;
    let refuse = |why: &str| format!("could not read {}: {why}", path.display());
    if !checked.file_type().is_file() {
        return Err(refuse(NOT_A_REGULAR_FILE_INSIDE));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK: a FIFO swapped in after the check must not block the
        // launch before the metadata comparison refuses it.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|error| refuse(&error.to_string()))?;
    let opened = file.metadata().map_err(|error| refuse(&error.to_string()))?;
    if !opened.is_file() {
        return Err(refuse(NOT_A_REGULAR_FILE_INSIDE));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (opened.dev(), opened.ino()) != (checked.dev(), checked.ino()) {
            return Err(refuse("the file changed after it was checked"));
        }
    }
    if opened.len() > MAX_AGENTS_MD_BYTES {
        return Err(refuse(&format!(
            "larger than the {MAX_AGENTS_MD_BYTES}-byte limit for an AGENTS.md"
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_AGENTS_MD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| refuse(&error.to_string()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_AGENTS_MD_BYTES {
        return Err(refuse(&format!(
            "larger than the {MAX_AGENTS_MD_BYTES}-byte limit for an AGENTS.md"
        )));
    }
    String::from_utf8(bytes).map_err(|_| refuse("not UTF-8 text"))
}

/// The text of `files`, root first, each headed by an HTML comment naming its
/// absolute path, for a copy or the last resort. Each file is re-checked as
/// [`chain`] does and read with [`read_checked`].
fn copied_text(files: &[PathBuf]) -> Result<String, String> {
    let mut parts = Vec::new();
    for path in files {
        let root = repository_root(path.parent().unwrap_or(path))
            .unwrap_or_else(|| path.parent().unwrap_or(path).to_path_buf());
        let checked = path
            .symlink_metadata()
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if !is_regular_file_inside(&root, path) {
            return Err(format!(
                "could not read {}: {NOT_A_REGULAR_FILE_INSIDE}",
                path.display()
            ));
        }
        let text = read_checked(path, &checked)?;
        parts.push(format!(
            "<!-- agent-config: {} (agents-md, copied at launch) -->\n{}",
            path.display(),
            text.trim_end()
        ));
    }
    Ok(parts.join("\n\n"))
}

/// The `@`-import lines of `files`, by absolute path: an import resolves
/// relative to the file that holds it, the session's own instruction file
/// ([`private_site`]), not the workspace
/// (<https://code.claude.com/docs/en/memory#claude-md-imports>).
fn import_text(files: &[PathBuf]) -> String {
    let mut text = "<!-- agent-config: the workspace's AGENTS.md (agents-md) -->".to_string();
    for path in files {
        text.push_str(&format!("\n@{}", path.display()));
    }
    text
}

fn list(files: &[PathBuf]) -> String {
    files
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// Native loading
// ---------------------------------------------------------------------------

/// Whether the agent reads the files itself in this launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Native {
    /// It does; the condition that holds, if the record has one.
    Holds(Option<String>),
    /// It does not read `missing` (all or some of the files): why.
    Fails {
        /// Why the native loading does not cover them.
        why: String,
        /// The files it does not read.
        missing: Vec<PathBuf>,
    },
    /// The condition cannot be checked at launch (Antigravity CLI's
    /// experiment flag): the condition.
    Unknowable(String),
}

/// The files Claude Code reads as project instructions whose presence turns
/// its `AGENTS.md` fallback off (Claude-Code.md § AGENTS.md fallback).
const CLAUDE_PROJECT_FILES: &[&str] = &["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"];

/// The first Claude Code project instruction file in `start` or any
/// ancestor of it. The walk goes above the repository root (measured on
/// 2.1.322: a `.claude/CLAUDE.md` in any ancestor turns the fallback off).
pub fn claude_md_above(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| {
        CLAUDE_PROJECT_FILES
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
    })
}

/// Check the facet's `native` feature for `target` in this launch.
pub fn native_check(
    target: &TargetAgent,
    facet: &ConfigFacet,
    context: &DeliveryContext,
    files: &[PathBuf],
) -> Native {
    let all = || files.to_vec();
    match facet.feature(AGENTS_MD_NATIVE) {
        ConfigSupport::Supported => Native::Holds(None),
        ConfigSupport::Partial(condition) => match target.agent {
            AgentSoftware::Claude => match claude_md_above(&context.workspace) {
                Some(path) => Native::Fails {
                    why: format!(
                        "{} is in the start directory or above, so Claude Code does not read \
                         AGENTS.md itself",
                        path.display()
                    ),
                    missing: all(),
                },
                None => Native::Holds(Some(
                    "no CLAUDE.md in the start directory or above".to_string(),
                )),
            },
            AgentSoftware::Gemini => match super::instructions::gemini_settings_listing(context) {
                Ok(Some(path)) => Native::Holds(Some(format!(
                    "{} lists AGENTS.md in context.fileName",
                    path.display()
                ))),
                Ok(None) => Native::Fails {
                    why: "no settings layer's context.fileName lists AGENTS.md".to_string(),
                    missing: all(),
                },
                Err(why) => Native::Fails {
                    why,
                    missing: all(),
                },
            },
            AgentSoftware::MinimaxCode => {
                let missing: Vec<PathBuf> = files
                    .iter()
                    .filter(|path| path.parent() != Some(context.workspace.as_path()))
                    .cloned()
                    .collect();
                if missing.is_empty() {
                    Native::Holds(Some(
                        "every AGENTS.md is in the start directory".to_string(),
                    ))
                } else {
                    Native::Fails {
                        why: format!(
                            "the agent reads {condition}, and {} is above the start directory",
                            list(&missing)
                        ),
                        missing,
                    }
                }
            }
            AgentSoftware::AntiGravity => Native::Unknowable(condition.to_string()),
            // A record ahead of the launcher: its condition is not guessed.
            _ => Native::Fails {
                why: format!(
                    "the agent reads AGENTS.md {condition}, a condition Agent Harbor does not \
                     check at launch"
                ),
                missing: all(),
            },
        },
        ConfigSupport::Unsupported(reason) => Native::Fails {
            why: format!("the agent does not read AGENTS.md itself: {reason}"),
            missing: all(),
        },
        ConfigSupport::Unverified(reason) => Native::Fails {
            why: format!("whether the agent reads AGENTS.md itself is unverified: {reason}"),
            missing: all(),
        },
    }
}

/// "measured on 2.1.322", or the documented source the record rests on.
fn basis_text(facet: &ConfigFacet) -> String {
    match facet.basis {
        Some(Basis::Measured { version, .. }) => format!("measured on {version}"),
        Some(Basis::Documented { source, .. }) => format!("documented in {source}, not measured"),
        None => "no capability record".to_string(),
    }
}

// ---------------------------------------------------------------------------
// The proxy step: the hook point the proxy delivery fills
// ---------------------------------------------------------------------------

/// Antigravity CLI's route through the proxy: the planned route its
/// `agents-md`, rules and instructions lines name
/// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "Antigravity
/// CLI's experiment flag", Report).
pub const EXPERIMENT_FLAG_ROUTE: &str = "the proxy turns enable-customization-kind-rule on \
                                         in listExperiments when Google's answer does not";

/// What Antigravity CLI's rules and instructions lines say without a proxy
/// in the path: whether they load is Google's answer's to decide.
pub const EXPERIMENT_FLAG_LOSS: &str = "loaded only if Google's listExperiments answer turns \
                                        enable-customization-kind-rule on";

/// What the proxy step (4) offers this launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyStep {
    /// Antigravity CLI: the proxy turns `enable-customization-kind-rule` on in
    /// the `listExperiments` answer it relays, so agy loads the files itself.
    /// The line is `delivered` with this route, and the plan asks the proxy
    /// for the edit ([`DeliveryPlanner::request_experiment_flag`]).
    ExperimentFlag(String),
    /// The chain stops at the proxy step: the value is the proxy's to deliver
    /// once its response edit runs. The line is `partial` with this detail
    /// (what the agent gets in the meantime). The read injection
    /// (`Proxy-Delivery.md` § The read injection, SAC-M16) replaces this with
    /// the planned route it hands the proxy (`ProxyDeliverySpec`).
    Pending(String),
    /// Not available: why. The chain goes on to the last resort.
    Unavailable(String),
}

/// The proxy step for `target` in `launch`
/// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § Where proxy
/// delivery ranks):
///
/// - no proxy in the path (`LaunchFacts::proxy_in_path` `Some(false)`):
///   unavailable;
/// - Antigravity CLI: the proxy turns `enable-customization-kind-rule` on in
///   the `listExperiments` answer it relays ([`ProxyStep::ExperimentFlag`]);
/// - any other agent: the read injection, available only where the agent's
///   `proxy-read` record is `supported`. No record exists yet, so every agent
///   takes the last resort.
pub fn proxy_step(target: &TargetAgent, launch: &LaunchFacts) -> ProxyStep {
    if launch.proxy_in_path == Some(false) {
        return ProxyStep::Unavailable(
            "no LLM API proxy relays this launch's model traffic".to_string(),
        );
    }
    if target.agent == AgentSoftware::AntiGravity {
        return ProxyStep::ExperimentFlag(EXPERIMENT_FLAG_ROUTE.to_string());
    }
    match target.facet(PROXY_READ).support {
        ConfigSupport::Supported => ProxyStep::Pending(
            "the proxy's read injection (Proxy-Delivery.md § The read injection) is not \
             implemented yet"
                .to_string(),
        ),
        ConfigSupport::Partial(why) => {
            ProxyStep::Unavailable(format!("the agent's proxy read is partial: {why}"))
        }
        ConfigSupport::Unsupported(why) => {
            ProxyStep::Unavailable(format!("the agent's proxy read is unsupported: {why}"))
        }
        ConfigSupport::Unverified(why) => {
            ProxyStep::Unavailable(format!("the agent's proxy read is unverified: {why}"))
        }
    }
}

// ---------------------------------------------------------------------------
// The chain
// ---------------------------------------------------------------------------

/// A location private to this session for an import or a copy (steps 2
/// and 3): a file only this session's agent reads, and the variables that
/// make the agent read it.
#[derive(Clone, Copy, Debug)]
pub struct PrivateSite {
    /// Where the file goes: a rule-1 site only (the session's own directory).
    pub sites: NativeSites,
    /// The file's name.
    pub file: &'static str,
    /// Variables the agent needs to read it.
    pub env: &'static [(&'static str, &'static str)],
}

/// Claude Code reads `CLAUDE.md` from an `--add-dir` directory only with
/// this variable set (<https://code.claude.com/docs/en/memory>, "Load memory
/// from additional directories").
pub const CLAUDE_ADDITIONAL_DIRECTORIES_CLAUDE_MD: &str =
    "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD";

/// Claude Code's session directory named with `--add-dir` (the one the
/// commands emitter uses too, so the launch names it once).
const CLAUDE_ADD_DIR: LaunchSite = LaunchSite {
    dir: super::commands::CLAUDE_ADD_DIR_NAME,
    inner: "",
    args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
};

/// Where `agent`'s import or copy may go: a location private to this
/// session, or `None`. The agent's user-level instruction file does not
/// qualify: it is in the agent's home, which every concurrent Agent
/// Harbor session of the agent shares (a managed home), or the user's own
/// (`--home-isolation host`), so a workspace's `AGENTS.md` written there
/// would reach sessions of other workspaces (Instructions-and-Rules.md
/// § `agents-md`: steps 2 and 3 use only a location private to the session).
pub fn private_site(agent: AgentSoftware) -> Option<PrivateSite> {
    match agent {
        AgentSoftware::Claude => Some(PrivateSite {
            sites: NativeSites {
                launch: Some(CLAUDE_ADD_DIR),
                home: None,
                workspace: None,
            },
            file: "CLAUDE.md",
            env: &[(CLAUDE_ADDITIONAL_DIRECTORIES_CLAUDE_MD, "1")],
        }),
        // MiniMax Code reads a user-level `AGENTS.md` only from its home
        // (`~/.minimax/AGENTS.md`, measured on 0.7.6): no session-private
        // location.
        _ => None,
    }
}

/// Why an agent with no [`private_site`] takes no import or copy.
const NO_PRIVATE_SITE: &str = "no location private to this session: the agent reads a \
                               user-level instruction file only from its home, which concurrent \
                               sessions of the agent in other workspaces share";

/// Plan `agents-md` for `target` and push its report line.
pub fn plan(
    inputs: &AgentConfigInputs<'_>,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) {
    let instructions = &inputs.resolution.instructions;
    let wanted = instructions.agents_md();
    let explicit = instructions.agents_md.as_ref();
    let line = ReportLine {
        key: format!("agent-config.{INSTRUCTIONS_AGENTS_MD}"),
        kind: "setting".to_string(),
        name: INSTRUCTIONS_AGENTS_MD.to_string(),
        result: ReportResult::Unsupported,
        detail: String::new(),
        native_name: None,
        layer: explicit.map_or_else(|| "default".to_string(), |value| value.layer.to_string()),
        required: false,
    };
    let facet = target.facet(INSTRUCTIONS_AGENTS_MD);
    let context = delivery.context().clone();
    let Chain { files, refused } = chain(&context.workspace);
    let native = native_check(target, &facet, &context, &files);
    let push = |report: &mut LaunchReport, mut line: ReportLine, result, detail: String| {
        line.result = result;
        line.detail = detail;
        report.push(line);
    };

    if !wanted {
        match native {
            Native::Holds(_) | Native::Unknowable(_) => push(
                report,
                line,
                ReportResult::Unsupported,
                "the agent reads it itself; Agent Harbor cannot stop it".to_string(),
            ),
            Native::Fails { .. } => push(
                report,
                line,
                ReportResult::Delivered,
                "nothing added".to_string(),
            ),
        }
        return;
    }
    if !refused.is_empty() {
        // SEC-1056: an AGENTS.md that is not a regular file inside the
        // repository is never delivered; its own line names it by path, so
        // the agents-md line keeps its single key.
        report.push(ReportLine {
            key: format!("agent-config.{INSTRUCTIONS_AGENTS_MD}.not-read"),
            kind: "setting".to_string(),
            name: INSTRUCTIONS_AGENTS_MD.to_string(),
            result: ReportResult::Ignored,
            detail: format!(
                "not delivered by Agent Harbor ({NOT_A_REGULAR_FILE_INSIDE}): {}",
                list(&refused)
            ),
            native_name: None,
            layer: line.layer.clone(),
            required: false,
        });
    }
    if let ConfigSupport::Unverified(reason) = facet.support {
        push(
            report,
            line,
            ReportResult::Unsupported,
            format!("unverified: {reason}"),
        );
        return;
    }
    if files.is_empty() {
        let root = repository_root(&context.workspace).unwrap_or_else(|| context.workspace.clone());
        push(
            report,
            line,
            ReportResult::Ignored,
            format!(
                "no AGENTS.md between the repository root {} and the start directory {}",
                root.display(),
                context.workspace.display()
            ),
        );
        return;
    }
    let (why, missing) = match native {
        Native::Holds(condition) => {
            let mut detail = format!("native: the agent reads it itself ({})", basis_text(&facet));
            if let Some(condition) = condition {
                detail.push_str(&format!(": {condition}"));
            }
            push(report, line, ReportResult::Delivered, detail);
            return;
        }
        Native::Fails { why, missing } => (why, missing),
        Native::Unknowable(condition) => (
            format!("the agent reads it natively {condition}"),
            files.clone(),
        ),
    };
    // Steps 1 to 3: the configuring step the record names.
    let why = match facet.native_form {
        Some(NativeForm::AgentsMd {
            step: AgentsMdStep::Setting,
            at,
        }) => match plan_setting(target, delivery, at) {
            Ok(Setting::Listed(path)) => {
                push(
                    report,
                    line,
                    ReportResult::Delivered,
                    format!(
                        "native: {} already lists AGENTS.md in {at} ({})",
                        path.display(),
                        basis_text(&facet)
                    ),
                );
                return;
            }
            Ok(Setting::Placed(placement, loss)) => {
                let mut line = line;
                line.native_name = Some(placement.path.display().to_string());
                push(
                    report,
                    line,
                    ReportResult::Partial,
                    format!(
                        "setting: {at} lists AGENTS.md in {} ({}); {loss}",
                        placement.path.display(),
                        placement.rule.describe()
                    ),
                );
                return;
            }
            Err(reason) => format!("{why}; the setting is not written: {reason}"),
        },
        Some(NativeForm::AgentsMd {
            step: step @ (AgentsMdStep::Import | AgentsMdStep::Copy),
            ..
        }) => match place_privately(target, delivery, step, &missing, &context.workspace) {
            Ok(placed) => {
                let mut line = line;
                line.native_name = Some(placed.path.display().to_string());
                let mut parts = Vec::new();
                if !placed.imported.is_empty() {
                    parts.push(format!(
                        "import: {} imported from {} ({})",
                        placed
                            .imported
                            .iter()
                            .map(|path| format!("@{}", path.display()))
                            .collect::<Vec<_>>()
                            .join(", "),
                        placed.path.display(),
                        placed.rule.describe()
                    ));
                }
                if !placed.copied.is_empty() {
                    let why_copied = if step == AgentsMdStep::Import {
                        format!("; {IMPORT_OUTSIDE_WORKING_DIRECTORIES}")
                    } else {
                        String::new()
                    };
                    parts.push(format!(
                        "copy: {} copied into {} ({}){why_copied}; {COPY_LOSSES}",
                        list(&placed.copied),
                        placed.path.display(),
                        placed.rule.describe()
                    ));
                }
                let result = if placed.copied.is_empty() {
                    ReportResult::Delivered
                } else {
                    ReportResult::Partial
                };
                push(report, line, result, parts.join("; "));
                return;
            }
            Err(reason) => format!("{why}; no {}: {reason}", step.id()),
        },
        Some(_) => format!(
            "{why}; the capability model's form for agents-md has no spelling in this launcher"
        ),
        None => why,
    };
    beyond_configuring(line, &missing, why, target, delivery, report);
}

/// Why a file outside the start directory is copied rather than imported:
/// Claude Code 2.1.322 does not follow an `@`-import of a file outside its
/// working directories (the start directory and the `--add-dir` ones):
/// started in `pkg/` with the import of the root `AGENTS.md` and
/// `pkg/AGENTS.md`, it sent `pkg/AGENTS.md` and not the root's (SAC-M16,
/// measured 2026-12-16).
const IMPORT_OUTSIDE_WORKING_DIRECTORIES: &str = "the agent does not follow an import of a file \
                                                  outside its working directories";

/// What [`place_privately`] wrote.
struct Placed {
    path: PathBuf,
    rule: DeliveryRule,
    /// The files the file imports.
    imported: Vec<PathBuf>,
    /// The files whose text the file carries.
    copied: Vec<PathBuf>,
}

/// Place the import or the copy of `missing` at `target`'s
/// [`private_site`], setting the variables the agent reads it under. An
/// import names only the files below the start directory `start`, the
/// agent's working directory; the others are copied, since the agent does
/// not follow an import outside its working directories. A placement
/// anywhere but this session's own directory is withdrawn: only that is
/// private to the session.
fn place_privately(
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    step: AgentsMdStep,
    missing: &[PathBuf],
    start: &Path,
) -> Result<Placed, String> {
    let site = private_site(target.agent).ok_or_else(|| NO_PRIVATE_SITE.to_string())?;
    let (imported, copied): (Vec<PathBuf>, Vec<PathBuf>) = match step {
        AgentsMdStep::Import => missing.iter().cloned().partition(|path| path.starts_with(start)),
        _ => (Vec::new(), missing.to_vec()),
    };
    let mut parts = Vec::new();
    if !copied.is_empty() {
        parts.push(copied_text(&copied)?);
    }
    if !imported.is_empty() {
        parts.push(import_text(&imported));
    }
    let mut contents = parts.join("\n\n").into_bytes();
    contents.push(b'\n');
    let placement = delivery
        .place(&site.sites, Path::new(site.file), contents)
        .map_err(|not_placed| not_placed.reason())?;
    if placement.rule != DeliveryRule::LaunchArgument {
        delivery.withdraw(&placement);
        return Err(format!(
            "{} is not private to this session ({})",
            placement.path.display(),
            placement.rule.describe()
        ));
    }
    for (name, value) in site.env {
        delivery.set_env(*name, *value);
    }
    Ok(Placed {
        path: placement.path,
        rule: placement.rule,
        imported,
        copied,
    })
}

/// Steps 4 to 6 for `missing`, after the configuring step was not taken
/// (`why`).
fn beyond_configuring(
    mut line: ReportLine,
    missing: &[PathBuf],
    why: String,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) {
    let why = match proxy_step(target, delivery.launch()) {
        ProxyStep::ExperimentFlag(route) => {
            delivery.request_experiment_flag(line.key.clone());
            line.result = ReportResult::Delivered;
            line.detail = format!("proxy: {route} ({why})");
            report.push(line);
            return;
        }
        ProxyStep::Pending(detail) => {
            line.result = ReportResult::Partial;
            line.detail = format!("proxy: {detail} ({why})");
            report.push(line);
            return;
        }
        ProxyStep::Unavailable(reason) => format!("{why}; {reason}"),
    };
    let text = match copied_text(missing) {
        Ok(text) => text,
        Err(error) => {
            line.result = ReportResult::Unsupported;
            line.detail = format!("{why}; {error}");
            report.push(line);
            return;
        }
    };
    let instructions = target.facet(INSTRUCTIONS);
    if instructions.feature("system-prompt").delivers() {
        delivery.append_system_prompt(text);
        line.result = ReportResult::Partial;
        line.native_name = Some("system prompt".to_string());
        line.detail = format!(
            "system prompt (`lite` append) of {}: {why}; {COPY_LOSSES}",
            list(missing)
        );
    } else if instructions.feature("first-turn").delivers() && delivery.prepend_first_turn(text) {
        line.result = ReportResult::Partial;
        line.native_name = Some("first user turn".to_string());
        line.detail = format!(
            "first user turn only, of {}: {why}; {COPY_LOSSES}",
            list(missing)
        );
    } else {
        line.result = ReportResult::Unsupported;
        line.detail = format!(
            "{why}; the agent has no system-prompt channel and this launch has no initial \
             prompt to carry AGENTS.md in the first user turn"
        );
    }
    report.push(line);
}

/// Antigravity CLI loads its rules and instruction files only when its
/// `listExperiments` answer turns `enable-customization-kind-rule` on
/// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "Antigravity CLI's
/// experiment flag"). For agy, every rule and instructions line that reached
/// a file it reads (not the system prompt or the first user turn) names the
/// route: with a proxy in the path the plan asks it to turn the flag on and
/// the line keeps its result, naming [`EXPERIMENT_FLAG_ROUTE`]; without one
/// the line is `partial`, [`EXPERIMENT_FLAG_LOSS`]. Called once the rules
/// and the instructions are planned; any other agent's lines are left as
/// they are.
pub fn name_experiment_flag_route(
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) {
    if target.agent != AgentSoftware::AntiGravity {
        return;
    }
    let route = match proxy_step(target, delivery.launch()) {
        ProxyStep::ExperimentFlag(route) => Some(route),
        ProxyStep::Pending(_) | ProxyStep::Unavailable(_) => None,
    };
    for line in report.lines.iter_mut().filter(|line| {
        matches!(line.kind.as_str(), "rule" | "instructions")
            && matches!(line.result, ReportResult::Delivered | ReportResult::Partial)
            && line
                .native_name
                .as_deref()
                .is_some_and(|name| name != "system prompt" && name != "first user turn")
    }) {
        let addition = match &route {
            Some(route) => {
                delivery.request_experiment_flag(line.key.clone());
                format!("proxy: {route}")
            }
            None => {
                line.result = ReportResult::Partial;
                EXPERIMENT_FLAG_LOSS.to_string()
            }
        };
        line.detail = if line.detail.is_empty() {
            addition
        } else {
            format!("{}; {addition}", line.detail)
        };
    }
}

// ---------------------------------------------------------------------------
// Step 1: the setting
// ---------------------------------------------------------------------------

enum Setting {
    /// A settings layer already lists it.
    Listed(PathBuf),
    /// The session's settings list it; the loss.
    Placed(Placement, &'static str),
}

/// Gemini CLI's loss with the setting: its workspace settings are read only
/// in a folder it trusts.
const GEMINI_TRUST: &str = "Gemini CLI reads workspace settings only in a folder it trusts (a \
                            non-interactive launch trusts it, an interactive one asks)";

/// Plan the context file-name setting for `target` (`at` as its record
/// spells it).
fn plan_setting(
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    at: &str,
) -> Result<Setting, String> {
    let Some((sites, own_name)) = super::instructions::agents_md_setting_site(target.agent) else {
        return Err(format!(
            "the agent reads AGENTS.md when its {at} setting lists it, and Agent Harbor has no \
             settings document of the session's own verified for this agent"
        ));
    };
    match super::instructions::plan_gemini_context_file_name(delivery, &sites, own_name)? {
        super::instructions::GeminiSetting::AlreadyListed(path) => Ok(Setting::Listed(path)),
        super::instructions::GeminiSetting::Placed(placement) => {
            Ok(Setting::Placed(placement, GEMINI_TRUST))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_config::delivery::AgentHome;

    fn context(workspace: &Path, home: &Path) -> DeliveryContext {
        DeliveryContext {
            session_dir: home.join("session"),
            home: AgentHome::Managed(home.to_path_buf()),
            workspace: workspace.to_path_buf(),
            first_turn: true,
        }
    }

    /// A temporary directory outside the operator's home where there is a
    /// `/tmp`: the test runner's temporary root is inside the home, below the
    /// operator's `~/.claude/CLAUDE.md`, which Claude Code's condition would
    /// find as an ancestor's file.
    fn scratch() -> tempfile::TempDir {
        let dir = if cfg!(unix) && Path::new("/tmp").is_dir() {
            tempfile::Builder::new().prefix("ah-agents-md-").tempdir_in("/tmp")
        } else {
            tempfile::tempdir()
        }
        .expect("tempdir");
        assert_eq!(
            claude_md_above(dir.path()),
            None,
            "the scratch directory's ancestors hold a Claude Code instruction file"
        );
        dir
    }

    /// A git repository with a root and a `pkg/` `AGENTS.md`.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let root = scratch();
        let ws = root.path().join("ws");
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        std::fs::create_dir_all(ws.join("pkg/deep")).unwrap();
        std::fs::write(ws.join(AGENTS_MD), "root\n").unwrap();
        std::fs::write(ws.join("pkg").join(AGENTS_MD), "pkg\n").unwrap();
        (root, ws)
    }

    #[test]
    fn the_chain_is_the_root_and_each_directory_down_to_the_start() {
        let (_root, ws) = repo();
        assert_eq!(chain_files(&ws), vec![ws.join(AGENTS_MD)]);
        assert_eq!(
            chain_files(&ws.join("pkg/deep")),
            vec![ws.join(AGENTS_MD), ws.join("pkg").join(AGENTS_MD)]
        );
        assert_eq!(repository_root(&ws.join("pkg/deep")), Some(ws.clone()));
        // Outside a repository: the start directory's own file only.
        let plain = scratch();
        std::fs::create_dir_all(plain.path().join("a")).unwrap();
        std::fs::write(plain.path().join(AGENTS_MD), "above\n").unwrap();
        assert!(chain_files(&plain.path().join("a")).is_empty());
        assert_eq!(
            chain_files(plain.path()),
            vec![plain.path().join(AGENTS_MD)]
        );
    }

    #[test]
    fn claude_md_is_found_in_the_start_directory_or_any_ancestor() {
        let (root, ws) = repo();
        assert_eq!(claude_md_above(&ws.join("pkg")), None);
        std::fs::create_dir_all(root.path().join(".claude")).unwrap();
        std::fs::write(root.path().join(".claude/CLAUDE.md"), "operator\n").unwrap();
        assert_eq!(
            claude_md_above(&ws.join("pkg")),
            Some(root.path().join(".claude/CLAUDE.md")),
            "an ancestor above the repository root counts"
        );
        std::fs::write(ws.join("pkg/CLAUDE.local.md"), "mine\n").unwrap();
        assert_eq!(
            claude_md_above(&ws.join("pkg")),
            Some(ws.join("pkg/CLAUDE.local.md")),
            "the nearest one is named"
        );
    }

    #[test]
    fn each_native_condition_is_checked_at_launch() {
        let (root, ws) = repo();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let check = |agent, version: &str, start: &Path| {
            let target = TargetAgent::new(agent, Some(version.to_string()));
            let facet = target.facet(INSTRUCTIONS_AGENTS_MD);
            native_check(&target, &facet, &context(start, &home), &chain_files(start))
        };
        // Supported: no condition.
        assert_eq!(
            check(AgentSoftware::Codex, "0.167.1", &ws),
            Native::Holds(None)
        );
        // Claude Code: no CLAUDE.md, then one.
        assert!(matches!(
            check(AgentSoftware::Claude, "2.1.322", &ws),
            Native::Holds(Some(_))
        ));
        std::fs::write(ws.join("CLAUDE.md"), "project\n").unwrap();
        match check(AgentSoftware::Claude, "2.1.322", &ws) {
            Native::Fails { why, missing } => {
                assert!(why.contains("CLAUDE.md"), "{why}");
                assert_eq!(missing, vec![ws.join(AGENTS_MD)]);
            }
            other => panic!("{other:?}"),
        }
        // MiniMax Code: the start directory's file only.
        assert!(matches!(
            check(AgentSoftware::MinimaxCode, "0.7.6", &ws),
            Native::Holds(Some(_))
        ));
        match check(AgentSoftware::MinimaxCode, "0.7.6", &ws.join("pkg")) {
            Native::Fails { missing, .. } => assert_eq!(missing, vec![ws.join(AGENTS_MD)]),
            other => panic!("{other:?}"),
        }
        // Gemini CLI: only a settings layer listing AGENTS.md.
        assert!(matches!(
            check(AgentSoftware::Gemini, "0.68.0", &ws),
            Native::Fails { .. }
        ));
        std::fs::create_dir_all(home.join(".gemini")).unwrap();
        std::fs::write(
            home.join(".gemini/settings.json"),
            r#"{"context": {"fileName": ["GEMINI.md", "AGENTS.md"]}}"#,
        )
        .unwrap();
        assert!(matches!(
            check(AgentSoftware::Gemini, "0.68.0", &ws),
            Native::Holds(Some(_))
        ));
        // Antigravity CLI: not knowable at launch.
        assert!(matches!(
            check(AgentSoftware::AntiGravity, "1.5.18", &ws),
            Native::Unknowable(_)
        ));
    }

    #[test]
    fn the_proxy_step_is_the_flag_edit_for_agy_and_unavailable_without_a_proxy_record() {
        let agy = TargetAgent::new(AgentSoftware::AntiGravity, Some("1.5.18".into()));
        let claude = TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into()));
        let in_path = LaunchFacts {
            proxy_in_path: Some(true),
            ..LaunchFacts::default()
        };
        let no_proxy = LaunchFacts {
            proxy_in_path: Some(false),
            ..LaunchFacts::default()
        };
        assert_eq!(
            proxy_step(&agy, &in_path),
            ProxyStep::ExperimentFlag(EXPERIMENT_FLAG_ROUTE.to_string())
        );
        assert!(matches!(
            proxy_step(&agy, &LaunchFacts::default()),
            ProxyStep::ExperimentFlag(_)
        ));
        assert!(
            matches!(proxy_step(&agy, &no_proxy), ProxyStep::Unavailable(why) if why.contains("no LLM API proxy"))
        );
        // No agent has a proxy-read record yet: the read is unverified.
        assert!(
            matches!(proxy_step(&claude, &in_path), ProxyStep::Unavailable(why) if why.contains("unverified"))
        );
    }

    #[test]
    fn copies_and_imports_name_each_file_by_its_absolute_path() {
        let (_root, ws) = repo();
        let files = chain_files(&ws.join("pkg"));
        let copy = copied_text(&files).unwrap();
        assert!(copy.starts_with(&format!(
            "<!-- agent-config: {}",
            ws.join(AGENTS_MD).display()
        )));
        assert!(copy.contains("root\n\n<!-- agent-config: "), "{copy}");
        assert!(copy.ends_with("pkg"), "{copy}");
        let import = import_text(&files);
        assert!(
            import.lines().any(|line| line == format!("@{}", ws.join(AGENTS_MD).display())),
            "{import}"
        );
        assert_eq!(
            import.lines().filter(|line| line.starts_with('@')).count(),
            2
        );
        assert!(copied_text(&[ws.join("missing/AGENTS.md")]).is_err());
    }

    // SEC-1056: only a regular file inside the repository is delivered. Each
    // test keeps a plain `AGENTS.md` as its control, which stays delivered.

    /// An `AGENTS.md` that is a link is refused, whether it names a file
    /// outside the repository or one inside it.
    #[cfg(unix)]
    #[test]
    fn a_linked_agents_md_is_not_delivered() {
        let (root, ws) = repo();
        let pkg = ws.join("pkg");
        let outside = root.path().join("outside.txt");
        std::fs::write(&outside, "OUTSIDE\n").unwrap();
        std::fs::remove_file(pkg.join(AGENTS_MD)).unwrap();
        std::os::unix::fs::symlink(&outside, pkg.join(AGENTS_MD)).unwrap();
        let found = chain(&pkg);
        assert_eq!(found.files, vec![ws.join(AGENTS_MD)], "{found:?}");
        assert_eq!(found.refused, vec![pkg.join(AGENTS_MD)], "{found:?}");
        assert_eq!(chain_files(&pkg), vec![ws.join(AGENTS_MD)]);

        std::fs::remove_file(pkg.join(AGENTS_MD)).unwrap();
        std::fs::write(pkg.join("inside.md"), "INSIDE\n").unwrap();
        std::os::unix::fs::symlink(pkg.join("inside.md"), pkg.join(AGENTS_MD)).unwrap();
        assert_eq!(chain(&pkg).refused, vec![pkg.join(AGENTS_MD)]);
    }

    /// An `AGENTS.md` below a linked directory is refused, even when the
    /// agent starts in that directory.
    #[cfg(unix)]
    #[test]
    fn an_agents_md_below_a_linked_directory_is_not_delivered() {
        let (root, ws) = repo();
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join(AGENTS_MD), "ELSEWHERE\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, ws.join("linked")).unwrap();
        let found = chain(&ws.join("linked"));
        assert_eq!(found.files, vec![ws.join(AGENTS_MD)], "{found:?}");
        assert_eq!(
            found.refused,
            vec![ws.join("linked").join(AGENTS_MD)],
            "{found:?}"
        );
    }

    /// A start directory reached through `..` cannot bring a file from
    /// outside the repository into the chain.
    #[test]
    fn a_parent_directory_step_does_not_leave_the_repository() {
        let (root, ws) = repo();
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(AGENTS_MD), "OUTSIDE\n").unwrap();
        let start = ws.join("..").join("outside");
        let found = chain(&start);
        assert_eq!(found.files, vec![ws.join(AGENTS_MD)], "{found:?}");
        assert_eq!(found.refused, vec![start.join(AGENTS_MD)], "{found:?}");
    }

    /// A copy reads the file the chain checked and nothing else: a file
    /// replaced after the check, or turned into a link, is not read, and the
    /// error names the path without any of the file's text.
    #[cfg(unix)]
    #[test]
    fn a_copy_reads_only_the_file_that_was_checked() {
        let (root, ws) = repo();
        let path = ws.join(AGENTS_MD);
        let checked = path.symlink_metadata().unwrap();
        assert_eq!(read_checked(&path, &checked).unwrap(), "root\n");

        let other = ws.join("other.md");
        std::fs::write(&other, "REPLACED\n").unwrap();
        std::fs::rename(&other, &path).unwrap();
        let error = read_checked(&path, &checked).unwrap_err();
        assert!(error.contains("changed after it was checked"), "{error}");
        assert!(!error.contains("REPLACED"), "{error}");

        let outside = root.path().join("outside.txt");
        std::fs::write(&outside, "OUTSIDE\n").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        let error = read_checked(&path, &checked).unwrap_err();
        assert!(!error.contains("OUTSIDE"), "{error}");
        let error = copied_text(std::slice::from_ref(&path)).unwrap_err();
        assert!(error.contains(NOT_A_REGULAR_FILE_INSIDE), "{error}");
        assert!(!error.contains("OUTSIDE"), "{error}");
    }

    /// A copy takes an `AGENTS.md` of up to [`MAX_AGENTS_MD_BYTES`] and
    /// refuses a longer one.
    #[test]
    fn a_copy_refuses_an_agents_md_over_the_size_limit() {
        let (_root, ws) = repo();
        let path = ws.join(AGENTS_MD);
        let limit = usize::try_from(MAX_AGENTS_MD_BYTES).unwrap();
        std::fs::write(&path, vec![b'a'; limit]).unwrap();
        assert!(copied_text(std::slice::from_ref(&path)).is_ok());
        std::fs::write(&path, vec![b'a'; limit + 1]).unwrap();
        let error = copied_text(std::slice::from_ref(&path)).unwrap_err();
        assert!(error.contains("limit"), "{error}");
    }
}
