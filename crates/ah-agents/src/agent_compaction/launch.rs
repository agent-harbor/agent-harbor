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
    format!("{OBSERVER_HOOK_PREFIX}{path}")
}

/// What every observer hook command starts with, before its log path: the
/// live Anti-Halting Monitor recognises Agent Harbor's own hook by it and
/// never takes it for a command the agent runs. Defined beside the rest of
/// the command selection the monitor and the command-trace shim share.
pub use ah_command_trace_proto::command_selection::OBSERVER_HOOK_PREFIX;

pub(crate) fn command_hook_group(command: &str) -> Value {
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
/// the settings already carry (the snapshot hook, the user's own). A hook
/// group identical to one already there is not added again, so a launch into
/// a session home an earlier launch configured does not make the agent run
/// the same hook twice per event.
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
            for item in overlay {
                if !base.contains(item) {
                    base.push(item.clone());
                }
            }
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
    codex_hook_trust_hash_with_timeout(event_key_label, command, CODEX_HOOK_DEFAULT_TIMEOUT_SECS)
}

/// [`codex_hook_trust_hash`] for a handler whose entry names its own
/// `timeout` (seconds): Codex hashes the timeout it runs the handler with,
/// so a handler written with `timeout = N` is trusted only by the hash of
/// `N` (measured with Codex CLI 0.167.1 through the session-flags layer,
/// SAC-M5).
pub fn codex_hook_trust_hash_with_timeout(
    event_key_label: &str,
    command: &str,
    timeout_secs: u64,
) -> String {
    // The canonical JSON, keys sorted at every level.
    let identity = format!(
        r#"{{"event_name":{},"hooks":[{{"async":false,"command":{},"timeout":{},"type":"command"}}]}}"#,
        json!(event_key_label),
        json!(command),
        timeout_secs,
    );
    let digest = Sha256::digest(identity.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// One command hook to install into Codex through its session-flags config
/// layer: the event it runs on, the snake-case label Codex derives its trust
/// key from (`codex-rs/hooks/src/lib.rs`, `hook_event_key_label`), and the
/// command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHookEntry {
    /// The event, as Codex's config spells it (`PostToolUse`).
    pub event: &'static str,
    /// The event's trust-key label (`post_tool_use`).
    pub label: &'static str,
    /// The shell command the hook runs.
    pub command: String,
    /// The handler's `timeout` in seconds, written into the entry and its
    /// trust hash; `None` leaves Codex's default (600 s), unwritten.
    pub timeout_secs: Option<u32>,
}

/// The compaction observer's hook entries.
fn compaction_hook_entries(launch: &CompactionLaunch) -> Vec<CodexHookEntry> {
    let command = hook_command(&launch.observer_log);
    CODEX_HOOK_EVENTS
        .iter()
        .map(|(event, label)| CodexHookEntry {
            event,
            label,
            command: command.clone(),
            timeout_secs: None,
        })
        .collect()
}

/// The one `hooks={…}` table holding every entry and the trust state Codex
/// requires before it runs each of them, or `None` for no entries.
///
/// There must be exactly **one** such override per launch: Codex applies a
/// `-c` override by inserting its value at the dotted path
/// (`codex-rs/config/src/overrides.rs`), so a second `-c hooks={…}` replaces
/// the first instead of merging with it. That is why every hook Agent Harbor
/// installs through `-c` (the compaction observer, the notification hook) is
/// collected here. Hooks from the user's own `config.toml` live in another
/// layer and are unaffected (`codex-rs/hooks/src/engine/discovery.rs`).
///
/// Entries for the same event become separate matcher groups, in order; the
/// trust key names the group's index within the event and the handler's
/// index within the group (`codex-rs/hooks/src/lib.rs`: `{source}:{label}:
/// {group_index}:{handler_index}`). No entry has a matcher, so each runs for
/// every tool, and the trust hash is the matcher-less identity
/// [`codex_hook_trust_hash`] computes.
pub fn codex_hooks_override(entries: &[CodexHookEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    // Events in first-appearance order, each with its groups in order.
    let mut events: Vec<(&'static str, Vec<&CodexHookEntry>)> = Vec::new();
    for entry in entries {
        match events.iter_mut().find(|(event, _)| *event == entry.event) {
            Some((_, groups)) => groups.push(entry),
            None => events.push((entry.event, vec![entry])),
        }
    }
    let literal = crate::codex::codex_toml_string_literal;
    let tables = events
        .iter()
        .map(|(event, groups)| {
            let groups = groups
                .iter()
                .map(|entry| match entry.timeout_secs {
                    None => format!(
                        "{{hooks=[{{type=\"command\",command={}}}]}}",
                        literal(&entry.command)
                    ),
                    Some(timeout) => format!(
                        "{{hooks=[{{type=\"command\",command={},timeout={timeout}}}]}}",
                        literal(&entry.command)
                    ),
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{event}=[{groups}]")
        })
        .collect::<Vec<_>>()
        .join(",");
    let state = events
        .iter()
        .flat_map(|(_, groups)| {
            groups.iter().enumerate().map(|(group_index, entry)| {
                format!(
                    "{}={{trusted_hash={}}}",
                    literal(&format!(
                        "{CODEX_SESSION_FLAGS_SOURCE}:{}:{group_index}:0",
                        entry.label
                    )),
                    literal(&codex_hook_trust_hash_with_timeout(
                        entry.label,
                        &entry.command,
                        entry.timeout_secs.map_or(CODEX_HOOK_DEFAULT_TIMEOUT_SECS, u64::from),
                    )),
                )
            })
        })
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("hooks={{{tables},state={{{state}}}}}"))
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
    codex_launch_overrides(Some(launch), &[])
}

/// [`codex_config_overrides`] for an optional compaction launch, with
/// `extra_hooks` (the notification hook) joining the observer hooks in the one
/// `hooks={…}` override a launch may carry ([`codex_hooks_override`]).
pub fn codex_launch_overrides(
    compaction: Option<&CompactionLaunch>,
    extra_hooks: &[CodexHookEntry],
) -> Vec<String> {
    let mut overrides = Vec::new();
    let mut entries = Vec::new();
    if let Some(launch) = compaction {
        if let Some(instructions) = &launch.instructions {
            overrides.push("-c".to_string());
            overrides.push(format!(
                "compact_prompt={}",
                crate::codex::codex_toml_string_literal(instructions)
            ));
        }
        entries.extend(compaction_hook_entries(launch));
    }
    entries.extend(extra_hooks.iter().cloned());
    if let Some(hooks) = codex_hooks_override(&entries) {
        overrides.push("-c".to_string());
        overrides.push(hooks);
    }
    overrides
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn codex_trust_hash_matches_an_independent_computation() {
        assert_eq!(
            codex_hook_trust_hash("pre_compact", "cat >> /tmp/x; echo >> /tmp/x"),
            "sha256:83fa7bc4b2e8fe362ad65c5c490b398bc2e014cc7d4cf8140ab65da825a95de5"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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

    /// Every `-c` hook travels in ONE `hooks={…}` override (a second would
    /// replace the first), and each handler gets the trust key of its own
    /// group and event.
    #[test]
    #[serial_test::parallel(env)]
    fn compaction_and_extra_hooks_share_one_override() {
        let launch = CompactionLaunch::new("/tmp/obs.log");
        let extra = [
            CodexHookEntry {
                event: "PostToolUse",
                label: "post_tool_use",
                command: "notify a".to_string(),
                timeout_secs: None,
            },
            CodexHookEntry {
                event: "PostToolUse",
                label: "post_tool_use",
                command: "notify b".to_string(),
                timeout_secs: None,
            },
        ];
        let overrides = codex_launch_overrides(Some(&launch), &extra);
        let hooks: Vec<&String> =
            overrides.iter().filter(|arg| arg.starts_with("hooks=")).collect();
        assert_eq!(hooks.len(), 1, "{overrides:?}");
        let parsed: toml::Value = toml::from_str(hooks[0]).expect("TOML");
        let table = &parsed["hooks"];
        assert!(table["PreCompact"].is_array() && table["PostCompact"].is_array());
        for (index, command) in ["notify a", "notify b"].into_iter().enumerate() {
            assert_eq!(
                table["PostToolUse"][index]["hooks"][0]["command"].as_str(),
                Some(command)
            );
            let key = format!("{CODEX_SESSION_FLAGS_SOURCE}:post_tool_use:{index}:0");
            assert_eq!(
                table["state"][&key]["trusted_hash"].as_str(),
                Some(codex_hook_trust_hash("post_tool_use", command).as_str()),
                "{key}"
            );
        }
        assert!(codex_launch_overrides(None, &[]).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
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

    /// A second launch into the same session home merges the same hook
    /// again; it must not be installed twice, or the agent runs it twice per
    /// event.
    #[test]
    #[serial_test::parallel(env)]
    fn merging_the_same_hook_twice_installs_it_once() {
        let mut base =
            json!({"hooks": {"AfterTool": [{"hooks": [{"type": "command", "command": "mine"}]}]}});
        let overlay =
            json!({"hooks": {"AfterTool": command_hook_group("ah agent notification-hook")}});
        merge_settings(&mut base, &overlay);
        merge_settings(&mut base, &overlay);
        let after = base["hooks"]["AfterTool"].as_array().unwrap();
        assert_eq!(after.len(), 2, "the user's hook and ours, once: {after:?}");
        assert_eq!(after[0]["hooks"][0]["command"], "mine");
    }
}
