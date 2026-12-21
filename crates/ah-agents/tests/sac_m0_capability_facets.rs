// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M0 (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
//! the per-agent skill and MCP capability facets equal the rows of the
//! configuration survey of 2026-12-04
//! (`docs/research/Agent-Configuration-Survey-2026-12/`), and the launchers
//! write skills where those agents read them.
//!
//! The skill and MCP facets are read as the Extensions translator reads them,
//! from the Agent Capability Model's configuration facet
//! (`extension_piece_support`, SAC-M10).
//!
//! No mocks: the facets are the production tables, and the launch checks run
//! the real `prepare_launch` of each launcher against temporary homes (nothing
//! is executed and no real agent home is touched).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::extensions_translate::{ExtensionPieceKind, extension_piece_support};
use ah_agents::{AgentExecutor, AgentLaunchConfig, SkillConfig};
use ah_domain_types::{AgentSoftware, ExtensionPieceSupport};

/// A per-test log; a failure names it instead of printing it.
struct Log(PathBuf);

impl Log {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-sac-m0-test-logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the log");
        Self(path)
    }

    fn record(&self, line: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
        let _ = writeln!(file, "{line}");
    }

    #[track_caller]
    fn check(&self, condition: bool, message: &str) {
        self.record(&format!(
            "{} {message}",
            if condition { "ok  " } else { "FAIL" }
        ));
        if !condition {
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            panic!("{message} (full log: {}, {size} bytes)", self.0.display());
        }
    }
}

const fn on(native_surface: &'static str) -> ExtensionPieceSupport {
    ExtensionPieceSupport::Supported { native_surface }
}
const UNVERIFIED: ExtensionPieceSupport = ExtensionPieceSupport::Unverified;
const UNSUPPORTED: ExtensionPieceSupport = ExtensionPieceSupport::Unsupported;

/// One survey row: the agent, its Extensions-translator skill and MCP facets,
/// and whether its launcher writes skills (`AgentExecutor::supports_skills`;
/// `None` for agents with no launcher in this crate).
///
/// A facet is `Supported` where the survey verified the native surface (vendor
/// docs or the installed CLI) and Agent Harbor delivers to it; `Unverified`
/// where the agent has the surface but Agent Harbor does not (yet) deliver to
/// it, or delivers only into an isolated home; `Unsupported` where the
/// agent has no local surface at all, or (the Antigravity GUI's MCP servers,
/// SEC-915) where its only location is the user's own home, which a launch
/// never writes. The comment on each row cites the survey.
const SURVEY_ROWS: &[(
    AgentSoftware,
    ExtensionPieceSupport,
    ExtensionPieceSupport,
    Option<bool>,
)] = &[
    // Claude: `.claude/skills` (D); `.mcp.json` / `--mcp-config` (D, L).
    (
        AgentSoftware::Claude,
        on(".claude/skills/<name>/SKILL.md"),
        on(".mcp.json"),
        Some(true),
    ),
    // Codex: repo `.agents/skills`, user `$HOME/.agents/skills` (D);
    // `[mcp_servers.<id>]` in config.toml (D, L).
    (
        AgentSoftware::Codex,
        on(".agents/skills/<name>/SKILL.md"),
        on(".codex/config.toml"),
        Some(true),
    ),
    // Gemini: `.agents/skills` beside `.gemini/skills` (D, L); settings.json
    // `mcpServers` (D, L).
    (
        AgentSoftware::Gemini,
        on(".agents/skills/<name>/SKILL.md"),
        on("~/.gemini/settings.json mcpServers"),
        Some(true),
    ),
    // Copilot: project `.github/skills`, `.agents/skills`, `.claude/skills`;
    // personal `~/.copilot/skills`, `~/.agents/skills` (D). The MCP launch
    // flag Agent Harbor uses is not confirmed by the current reference.
    (
        AgentSoftware::Copilot,
        on(".agents/skills/<name>/SKILL.md"),
        UNVERIFIED,
        Some(true),
    ),
    // Cursor: `.cursor/skills`, `.agents/skills` (D); `.cursor/mcp.json` (D, L).
    (
        AgentSoftware::CursorCli,
        on(".cursor/skills/<name>/SKILL.md"),
        on(".cursor/mcp.json"),
        Some(true),
    ),
    (
        AgentSoftware::Cursor,
        on(".cursor/skills/<name>/SKILL.md"),
        on(".cursor/mcp.json"),
        Some(true),
    ),
    // Amp: `.agents/skills`, `~/.config/amp/skills` (D); `--mcp-config` (L).
    (
        AgentSoftware::Amp,
        on(".agents/skills/<name>/SKILL.md"),
        on("amp --mcp-config"),
        Some(true),
    ),
    // Goose: `.agents/skills` (D), no Agent Harbor writer; extensions (D).
    (
        AgentSoftware::Goose,
        UNVERIFIED,
        on("goose --with-remote-extension / --with-extension"),
        Some(false),
    ),
    // Muse: skills (L), no writer; `-c mcpServers.<name>=` (measured).
    (
        AgentSoftware::Muse,
        UNVERIFIED,
        on("muse -c mcpServers.<name>=…"),
        Some(false),
    ),
    // OpenCode, Qwen, Grok: skills and MCP exist (D/L), no Agent Harbor
    // delivery to either.
    (AgentSoftware::Opencode, UNVERIFIED, UNVERIFIED, Some(false)),
    (AgentSoftware::Qwen, UNVERIFIED, UNVERIFIED, Some(false)),
    (AgentSoftware::Grok, UNVERIFIED, UNVERIFIED, Some(false)),
    // ZCode, MiniMax Code: MCP delivered only into an isolated home (a
    // host-home launch with MCP servers is refused), no skill writer.
    (AgentSoftware::Zcode, UNVERIFIED, UNVERIFIED, Some(false)),
    (
        AgentSoftware::MinimaxCode,
        UNVERIFIED,
        UNVERIFIED,
        Some(false),
    ),
    // Antigravity: `.agents/skills` (D), no writer; `mcp_config.json` (D).
    (
        AgentSoftware::AntiGravity,
        UNVERIFIED,
        UNVERIFIED,
        Some(false),
    ),
    // The Antigravity GUI's MCP servers live in the user's own
    // `~/.gemini/config/mcp_config.json`, which its launcher never writes
    // (SEC-915): `unsupported`, `no-session-private-location`.
    (
        AgentSoftware::Antigravity,
        UNVERIFIED,
        UNSUPPORTED,
        Some(false),
    ),
    // No local surface at all.
    (AgentSoftware::Acp, UNSUPPORTED, UNSUPPORTED, None),
    (AgentSoftware::CloudCodex, UNSUPPORTED, UNSUPPORTED, None),
    (AgentSoftware::CloudCopilot, UNSUPPORTED, UNSUPPORTED, None),
    (AgentSoftware::CloudCursor, UNSUPPORTED, UNSUPPORTED, None),
];

/// The launcher of `software`, if this crate has one.
fn executor(software: AgentSoftware) -> Option<Box<dyn AgentExecutor>> {
    Some(match software {
        AgentSoftware::Claude => Box::new(ah_agents::claude()),
        AgentSoftware::Codex => Box::new(ah_agents::codex()),
        AgentSoftware::Gemini => Box::new(ah_agents::gemini()),
        AgentSoftware::Copilot => Box::new(ah_agents::copilot_cli()),
        AgentSoftware::CursorCli => Box::new(ah_agents::cursor_cli()),
        AgentSoftware::Cursor => Box::new(ah_agents::cursor()),
        AgentSoftware::Amp => Box::new(ah_agents::amp()),
        AgentSoftware::Goose => Box::new(ah_agents::goose()),
        AgentSoftware::Muse => Box::new(ah_agents::muse()),
        AgentSoftware::Opencode => Box::new(ah_agents::opencode()),
        AgentSoftware::Qwen => Box::new(ah_agents::qwen()),
        AgentSoftware::Grok => Box::new(ah_agents::grok()),
        AgentSoftware::Zcode => Box::new(ah_agents::zcode()),
        AgentSoftware::MinimaxCode => Box::new(ah_agents::minimax_code()),
        AgentSoftware::AntiGravity => Box::new(ah_agents::antigravity()),
        AgentSoftware::Antigravity => Box::new(ah_agents::antigravity_gui()),
        _ => return None,
    })
}

#[test]
fn sac_m0_capability_facets_match_survey() {
    let log = Log::new("sac_m0_capability_facets_match_survey");
    for software in AgentSoftware::all() {
        log.check(
            SURVEY_ROWS.iter().any(|(row, ..)| row == software),
            &format!("{software:?} has a survey row"),
        );
    }
    for (software, skills, mcp, writes_skills) in SURVEY_ROWS {
        // The skill and MCP facets are the configuration facet's `skills`
        // and `mcp-servers` records (SAC-M10), as the Extensions translator
        // reads them.
        let caps_skills = extension_piece_support(*software, ExtensionPieceKind::Skill);
        let caps_mcp = extension_piece_support(*software, ExtensionPieceKind::Mcp);
        log.record(&format!(
            "{software:?}: skills {caps_skills:?}, mcp {caps_mcp:?}"
        ));
        log.check(
            caps_skills == *skills,
            &format!("{software:?} skills facet {caps_skills:?} == survey {skills:?}"),
        );
        log.check(
            caps_mcp == *mcp,
            &format!("{software:?} MCP facet {caps_mcp:?} == survey {mcp:?}"),
        );
        let launcher = executor(*software).map(|agent| agent.supports_skills());
        log.check(
            launcher == *writes_skills,
            &format!("{software:?} supports_skills() {launcher:?} == survey {writes_skills:?}"),
        );
        // A translator-supported skill must reach a launcher that writes it.
        if skills.is_supported() {
            log.check(
                *writes_skills == Some(true),
                &format!("{software:?}: a supported skill facet has a skill-writing launcher"),
            );
        }
    }
}

fn skill() -> SkillConfig {
    SkillConfig {
        name: "sac-m0-skill".to_string(),
        content: "---\nname: sac-m0-skill\ndescription: d\n---\nbody\n".to_string(),
    }
}

fn launch_config(home: &Path, work: &Path) -> AgentLaunchConfig {
    AgentLaunchConfig::new(home)
        .working_dir(work)
        .api_key("test-key")
        .copy_credentials(false)
        .skill(skill())
}

/// Each skill-writing launcher puts the skill where its agent reads user
/// skills inside the session home, and nowhere in the workspace. Copilot's is
/// `$COPILOT_HOME/skills` (personal), never the project `.copilot/skills` the
/// old spec named; Gemini's is `~/.gemini/skills`; Codex's is the session
/// `$CODEX_HOME/skills`, the deprecated user location Codex still reads.
#[tokio::test]
async fn sac_m0_launchers_write_skills_where_the_agent_reads_them() {
    let log = Log::new("sac_m0_launchers_write_skills_where_the_agent_reads_them");
    let cases: [(AgentSoftware, &str); 4] = [
        (
            AgentSoftware::Copilot,
            ".copilot/skills/sac-m0-skill/SKILL.md",
        ),
        (
            AgentSoftware::Gemini,
            ".gemini/skills/sac-m0-skill/SKILL.md",
        ),
        (
            AgentSoftware::Amp,
            ".config/amp/skills/sac-m0-skill/SKILL.md",
        ),
        (
            AgentSoftware::Claude,
            ".claude/skills/sac-m0-skill/SKILL.md",
        ),
    ];
    for (software, relative) in cases {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let agent = executor(software).expect("a launcher");
        let cmd = agent.prepare_launch(launch_config(home.path(), work.path())).await;
        log.record(&format!(
            "{software:?}: prepare_launch ok = {}",
            cmd.is_ok()
        ));
        let cmd = match cmd {
            Ok(cmd) => cmd,
            Err(e) => {
                log.check(false, &format!("{software:?} prepare_launch failed: {e}"));
                unreachable!()
            }
        };
        let written = home.path().join(relative);
        log.check(
            std::fs::read_to_string(&written).ok().as_deref() == Some(skill().content.as_str()),
            &format!("{software:?} wrote the skill to <home>/{relative}"),
        );
        let in_workspace = std::fs::read_dir(work.path()).map(|d| d.count()).unwrap_or(0);
        log.check(
            in_workspace == 0,
            &format!("{software:?} wrote nothing in the workspace"),
        );
        if software == AgentSoftware::Copilot {
            let copilot_home = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "COPILOT_HOME")
                .and_then(|(_, value)| value.map(PathBuf::from));
            log.check(
                copilot_home.as_deref() == Some(home.path().join(".copilot").as_path()),
                "Copilot runs with COPILOT_HOME=<home>/.copilot, whose skills/ is the personal location",
            );
        }
    }
}
