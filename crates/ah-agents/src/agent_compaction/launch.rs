// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an agent is launched with so the substrate can observe its
//! compactions and, for Codex, carry their instructions.
//!
//! Every surveyed agent reports a compaction through a **command hook**: it
//! runs a shell command with the hook's JSON payload on stdin. The observer
//! hook ([`hook_command`]) appends that payload, one line per hook run, to an
//! **observer log** the substrate tails ([`super::observer::HookLogTailer`]).
//! The hook writes nothing to stdout, so it never feeds anything back into the
//! agent's context, and it cannot block the compaction (every agent treats a
//! hook without output as "continue").
//!
//! - Claude Code: `PreCompact` and `PostCompact` in its settings
//!   ([`claude_hook_settings`]; `specs/3rd-Party-Agents/Claude-Code-Hooks.md`).
//! - Codex: `PreCompact` and `PostCompact` passed as `-c hooks=…`, together
//!   with the trust state Codex 0.154 requires before it runs a non-managed
//!   hook, and `compact_prompt` for the instructions
//!   ([`codex_config_overrides`]).
//! - Gemini CLI: `PreCompress` in its `settings.json`
//!   ([`gemini_hook_settings`]); it has no end hook.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// How a session's compactions are configured at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionLaunch {
    /// The instructions, for an agent that takes them at launch (Codex's
    /// `compact_prompt`). Claude Code takes them per compaction instead, and
    /// Gemini CLI not at all, so their launchers ignore this.
    pub instructions: Option<String>,
    /// Where the observer hook appends each hook payload.
    pub observer_log: PathBuf,
}

impl CompactionLaunch {
    /// Observe compactions into `observer_log`, carrying no instructions.
    pub fn new(observer_log: impl Into<PathBuf>) -> Self {
        Self {
            instructions: None,
            observer_log: observer_log.into(),
        }
    }

    /// Carry `instructions` where the agent takes them at launch.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
}

/// The shell command an observer hook runs: append one line to
/// `observer_log` holding the time the hook ran, a tab, and the payload it
/// read on stdin.
///
/// The time is the hook's own, not the time the substrate reads the log, so a
/// compaction's start and end order correctly against the provider requests
/// around them ([`super::observer::attach_context_tokens`]). It is GNU
/// `date`'s nanosecond form; a `date` without `%N` writes a stamp that does
/// not parse, and the reader falls back to its read time. POSIX `sh` syntax
/// (every surveyed agent runs command hooks through a shell); the path is
/// single-quoted.
pub fn hook_command(observer_log: &Path) -> String {
    let path = shell_words::quote(&observer_log.to_string_lossy()).into_owned();
    format!("{{ printf '%s\\t' \"$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)\"; cat; echo; }} >> {path}")
}

fn command_hook_group(command: &str) -> Value {
    json!([{ "hooks": [{ "type": "command", "command": command }] }])
}

/// Claude Code settings that run the observer hook on `PreCompact` (whose
/// payload carries `trigger` and `custom_instructions`) and `PostCompact`
/// (`trigger` and `compact_summary`).
pub fn claude_hook_settings(observer_log: &Path) -> Value {
    let command = hook_command(observer_log);
    json!({
        "hooks": {
            "PreCompact": command_hook_group(&command),
            "PostCompact": command_hook_group(&command),
        }
    })
}

/// Gemini CLI settings that run the observer hook on `PreCompress` (whose
/// payload carries `trigger`). Gemini CLI 0.40.1 fires `PreCompress` before
/// every automatic compression CHECK, including the ones that find nothing to
/// do, so an `auto` start is confirmed only by the end the TUI reports
/// ([`super::observer::ScreenSignalScanner`]).
pub fn gemini_hook_settings(observer_log: &Path) -> Value {
    json!({
        "hooks": {
            "PreCompress": command_hook_group(&hook_command(observer_log)),
        }
    })
}

/// Merge `overlay` into `base`, objects recursively; an array under `hooks`
/// is extended rather than replaced, so an observer hook joins whatever hooks
/// the settings already carry (the snapshot hook, the user's own).
pub fn merge_settings(base: &mut Value, overlay: &Value) {
    merge_at(base, overlay, false);
}

fn merge_at(base: &mut Value, overlay: &Value, under_hooks: bool) {
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            for (key, value) in overlay {
                let child_under_hooks = under_hooks || key == "hooks";
                match base.get_mut(key) {
                    Some(existing) => merge_at(existing, value, child_under_hooks),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (Value::Array(base), Value::Array(overlay)) if under_hooks => {
            base.extend(overlay.iter().cloned());
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

/// The Codex hook events the observer uses, with the key label Codex derives
/// their trust key from (`codex-rs/hooks/src/lib.rs`, `hook_event_key_label`).
const CODEX_HOOK_EVENTS: [(&str, &str); 2] = [
    ("PreCompact", "pre_compact"),
    ("PostCompact", "post_compact"),
];

/// The default timeout Codex normalises a command hook to before hashing it
/// (`codex-rs/hooks/src/engine/discovery.rs`, `normalize_command_hook`).
const CODEX_HOOK_DEFAULT_TIMEOUT_SECS: u64 = 600;

/// The config layer path Codex attributes `-c` overrides to, which keys a
/// session-flag hook's trust state (`codex-rs/hooks/src/engine/discovery.rs`,
/// `config_toml_source_path` for `ConfigLayerSource::SessionFlags`).
#[cfg(not(windows))]
const CODEX_SESSION_FLAGS_SOURCE: &str = "/<session-flags>/config.toml";
#[cfg(windows)]
const CODEX_SESSION_FLAGS_SOURCE: &str = r"C:\<session-flags>\config.toml";

/// The trust hash Codex 0.154 requires of a non-managed command hook before it
/// runs it.
///
/// Codex hashes a normalised identity of the hook (`codex-rs/hooks/src/engine/
/// discovery.rs`, `hook_hash`): `{event_name, matcher?, hooks: [handler]}` with
/// the handler's timeout filled in, converted to TOML and back to JSON with
/// sorted keys, serialised compactly, SHA-256, prefixed `sha256:`
/// (`codex-rs/config/src/fingerprint.rs`, `version_for_toml`). The hook runs
/// only when `hooks.state.<key>.trusted_hash` equals it. Writing the hash for
/// the observer hook trusts exactly that hook — unlike
/// `--dangerously-bypass-hook-trust`, which would also run any hook a
/// repository ships, unreviewed.
pub fn codex_hook_trust_hash(event_key_label: &str, command: &str) -> String {
    // The canonical JSON, keys sorted at every level.
    let identity = format!(
        r#"{{"event_name":{},"hooks":[{{"async":false,"command":{},"timeout":{},"type":"command"}}]}}"#,
        json!(event_key_label),
        json!(command),
        CODEX_HOOK_DEFAULT_TIMEOUT_SECS,
    );
    let digest = Sha256::digest(identity.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// The `-c` overrides that make Codex observable and, when the launch names
/// instructions, carry them: `compact_prompt=<instructions>` and one
/// `hooks={…}` table holding the `PreCompact`/`PostCompact` observer hooks and
/// their trust state.
///
/// `compact_prompt` **replaces** Codex's own summarisation prompt
/// (`codex-rs/core/src/tasks/compact.rs`) and is read only by a local
/// compaction ([`super::CompactionProvider`]).
pub fn codex_config_overrides(launch: &CompactionLaunch) -> Vec<String> {
    let command = hook_command(&launch.observer_log);
    let group = format!(
        "[{{hooks=[{{type=\"command\",command={}}}]}}]",
        crate::codex::codex_toml_string_literal(&command)
    );
    let events = CODEX_HOOK_EVENTS
        .iter()
        .map(|(event, _)| format!("{event}={group}"))
        .collect::<Vec<_>>()
        .join(",");
    let state = CODEX_HOOK_EVENTS
        .iter()
        .map(|(_, label)| {
            format!(
                "{}={{trusted_hash={}}}",
                crate::codex::codex_toml_string_literal(&format!(
                    "{CODEX_SESSION_FLAGS_SOURCE}:{label}:0:0"
                )),
                crate::codex::codex_toml_string_literal(&codex_hook_trust_hash(label, &command)),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let mut overrides = Vec::new();
    if let Some(instructions) = &launch.instructions {
        overrides.push("-c".to_string());
        overrides.push(format!(
            "compact_prompt={}",
            crate::codex::codex_toml_string_literal(instructions)
        ));
    }
    overrides.push("-c".to_string());
    overrides.push(format!("hooks={{{events},state={{{state}}}}}"));
    overrides
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_command_quotes_the_log_path() {
        let command = hook_command(Path::new("/tmp/a b/it's.log"));
        assert_eq!(
            command,
            r#"{ printf '%s\t' "$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)"; cat; echo; } >> '/tmp/a b/it'\''s.log'"#
        );
    }

    /// The command really writes a line the observer reads: run it through
    /// `sh` with a hook payload on stdin.
    #[cfg(unix)]
    #[test]
    fn hook_command_writes_a_stamped_line_the_observer_parses() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("obs.log");
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(hook_command(&log))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                br#"{"hook_event_name":"PreCompact","trigger":"manual","custom_instructions":"x"}"#,
            )
            .unwrap();
        assert!(child.wait().unwrap().success());
        let mut tailer = crate::agent_compaction::observer::HookLogTailer::new(&log);
        let signals = tailer.poll().unwrap();
        assert_eq!(signals.len(), 1, "{:?}", std::fs::read_to_string(&log));
        let age = chrono::Utc::now() - signals[0].at();
        assert!(
            age < chrono::Duration::seconds(30),
            "the hook's own time: {age}"
        );
    }

    /// The hash of a fixed hook, computed independently (Python `json.dumps`
    /// with sorted keys and compact separators, then SHA-256 — the same
    /// recipe that produced a trust hash Codex 0.154.0 accepted). The
    /// end-to-end tests prove the live agent runs hooks trusted this way.
    #[test]
    fn codex_trust_hash_matches_an_independent_computation() {
        assert_eq!(
            codex_hook_trust_hash("pre_compact", "cat >> /tmp/x; echo >> /tmp/x"),
            "sha256:83fa7bc4b2e8fe362ad65c5c490b398bc2e014cc7d4cf8140ab65da825a95de5"
        );
    }

    #[test]
    fn codex_overrides_carry_prompt_hooks_and_trust() {
        let launch = CompactionLaunch::new("/tmp/obs.log").with_instructions("keep \"refs\"");
        let overrides = codex_config_overrides(&launch);
        assert_eq!(overrides[0], "-c");
        assert_eq!(overrides[1], r#"compact_prompt="keep \"refs\"""#);
        let hooks: toml::Value = toml::from_str(&overrides[3]).expect("hooks override is TOML");
        let hooks = &hooks["hooks"];
        for (event, label) in CODEX_HOOK_EVENTS {
            let command = hooks[event][0]["hooks"][0]["command"].as_str().unwrap();
            assert_eq!(command, hook_command(Path::new("/tmp/obs.log")));
            let key = format!("{CODEX_SESSION_FLAGS_SOURCE}:{label}:0:0");
            assert_eq!(
                hooks["state"][&key]["trusted_hash"].as_str().unwrap(),
                codex_hook_trust_hash(label, command)
            );
        }
        // No instructions: hooks only.
        assert_eq!(
            codex_config_overrides(&CompactionLaunch::new("/tmp/o")).len(),
            2
        );
    }

    #[test]
    fn merging_appends_hooks_and_keeps_other_settings() {
        let mut base = json!({
            "model": "x",
            "hooks": {"PostToolUse": [{"matcher": "Bash", "hooks": []}],
                      "PreCompact": [{"hooks": [{"type": "command", "command": "mine"}]}]}
        });
        merge_settings(&mut base, &claude_hook_settings(Path::new("/l")));
        assert_eq!(base["model"], "x");
        assert_eq!(base["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
        let pre = base["hooks"]["PreCompact"].as_array().unwrap();
        assert_eq!(
            pre.len(),
            2,
            "the user's hook is kept and the observer appended"
        );
        assert_eq!(pre[0]["hooks"][0]["command"], "mine");
        assert_eq!(base["hooks"]["PostCompact"].as_array().unwrap().len(), 1);
    }
}
