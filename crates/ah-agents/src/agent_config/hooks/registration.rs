// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native registrations of the hook shim, one renderer per
//! [`HookRegistration`] form (`specs/Shared-Agent-Configuration/Hooks.md`
//! § Native registration).
//!
//! Every entry runs `ah agent-hook run --session <snapshot> --digest <sha256>
//! <hook-id>` ([`ShimEntry`]): the hook's command, matcher and timeout policy
//! live in the session's snapshot, never in the registration, so the command
//! line an agent shows its model carries no command text or secret.
//!
//! Two kinds of form:
//!
//! - **Launch forms** ([`LaunchHookRegistration`]) are merged by the agent's
//!   launcher into the hook configuration it already passes for Agent
//!   Harbor's own hooks, after them: Claude Code's `--settings` document
//!   ([`merge_claude_settings`]), Codex CLI's one `-c hooks={…}` override
//!   ([`LaunchHookRegistration::codex_entries`]) and Muse Code's
//!   `-c hooks.<Event>=…` overrides ([`muse_hook_overrides`]). They hold for
//!   the agent's process alone.
//! - **File forms** are session-named files the translator places in the
//!   agent's managed home (delivery rule 2): Gemini CLI's and Qwen Code's
//!   extensions ([`gemini_extension_files`], [`qwen_extension_files`]), Grok
//!   Build's and Copilot CLI's hooks files ([`grok_hooks_file`],
//!   [`copilot_hooks_file`]), Goose's and Antigravity CLI's plugins
//!   ([`goose_plugin_files`], [`antigravity_plugin_files`]) and the OpenCode
//!   and Amp plugins ([`opencode_plugin`], [`amp_plugin`]); and Cursor CLI's
//!   project `hooks.json` ([`cursor_hooks_file`]), placed in the workspace
//!   (rule 3) because its user-level file is one document Agent Harbor's
//!   own turn hooks are merged into. Agent Harbor has no hooks of its own in
//!   those files, so its own hooks are separate entries the agent runs as
//!   well. ZCode's `hooks` configuration ([`zcode_hooks_config`]) is rendered
//!   but has no session-private location (`Hooks.md` § Native registration).

use std::collections::BTreeMap;

use ah_config_types::agent_config::HookEvent;
use ah_scenario_format::agent_question::config_facet::HookRegistration;
use serde_json::{Value, json};

use crate::agent_compaction::launch::CodexHookEntry;

/// One registered hook: what the agent runs, on which native event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShimEntry {
    /// The hook's `id`.
    pub hook_id: String,
    /// The neutral event.
    pub event: HookEvent,
    /// The native event it is registered under.
    pub native_event: &'static str,
    /// `ah agent-hook run --session <path> --digest <d> <id>`.
    pub argv: Vec<String>,
    /// The effective timeout, in seconds.
    pub timeout_secs: u32,
}

impl ShimEntry {
    /// The argv as one POSIX shell command line, each word quoted when it
    /// needs to be (every command-hook agent measured runs the entry with a
    /// shell).
    pub fn command_line(&self) -> String {
        shell_words::join(&self.argv)
    }
}

/// The shim's argv for one hook.
pub fn shim_argv(ah_program: &str, session_file: &str, digest: &str, hook_id: &str) -> Vec<String> {
    vec![
        ah_program.to_string(),
        "agent-hook".to_string(),
        "run".to_string(),
        "--session".to_string(),
        session_file.to_string(),
        "--digest".to_string(),
        digest.to_string(),
        hook_id.to_string(),
    ]
}

/// A launch form: the entries the launcher merges into its own hook
/// configuration, after Agent Harbor's own entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchHookRegistration {
    /// The form ([`HookRegistration::ClaudeSettingsFlag`],
    /// [`HookRegistration::CodexConfigFlag`] or
    /// [`HookRegistration::MuseConfigFlag`]).
    pub registration: HookRegistration,
    /// The entries, in registration order.
    pub entries: Vec<ShimEntry>,
}

/// The events of `entries` in first-appearance order, each with its entries.
fn by_event(entries: &[ShimEntry]) -> Vec<(&'static str, Vec<&ShimEntry>)> {
    let mut events: Vec<(&'static str, Vec<&ShimEntry>)> = Vec::new();
    for entry in entries {
        match events.iter_mut().find(|(event, _)| *event == entry.native_event) {
            Some((_, list)) => list.push(entry),
            None => events.push((entry.native_event, vec![entry])),
        }
    }
    events
}

/// One Claude-shaped matcher group running `entry`, `timeout` in seconds.
/// A tool event's group carries `"matcher": "*"` (the shape the Grok and
/// Muse fixtures registered); the shim applies the neutral matcher itself.
fn claude_group(entry: &ShimEntry) -> Value {
    let mut group = json!({
        "hooks": [{
            "type": "command",
            "command": entry.command_line(),
            "timeout": entry.timeout_secs,
        }]
    });
    if entry.event.is_tool_event() {
        group["matcher"] = json!("*");
    }
    group
}

/// `{"hooks": {<Event>: [group, …]}}` in Claude Code's shape, one group per
/// entry.
fn claude_hooks_document(entries: &[ShimEntry]) -> Value {
    let mut hooks = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        hooks.insert(
            event.to_string(),
            Value::Array(list.into_iter().map(claude_group).collect()),
        );
    }
    json!({ "hooks": hooks })
}

/// Append the registration's groups to Claude Code process settings, after
/// any group already under the same event (Agent Harbor's own hooks, which
/// the launcher put there first).
pub fn merge_claude_settings(settings: &mut Value, registration: &LaunchHookRegistration) {
    if !settings.is_object() {
        *settings = json!({});
    }
    let Value::Object(document) = claude_hooks_document(&registration.entries) else {
        return;
    };
    let Some(Value::Object(new_hooks)) = document.get("hooks").cloned() else {
        return;
    };
    let hooks = settings
        .as_object_mut()
        .map(|map| map.entry("hooks").or_insert_with(|| json!({})));
    let Some(hooks) = hooks else {
        return;
    };
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let Some(hooks) = hooks.as_object_mut() else {
        return;
    };
    for (event, groups) in new_hooks {
        let slot = hooks.entry(event).or_insert_with(|| json!([]));
        if !slot.is_array() {
            *slot = json!([]);
        }
        if let (Some(slot), Value::Array(groups)) = (slot.as_array_mut(), groups) {
            slot.extend(groups);
        }
    }
}

/// Codex CLI's trust-key label of a Claude event name
/// (`codex-rs/hooks/src/lib.rs`, `hook_event_key_label`).
pub fn codex_label(native_event: &str) -> Option<&'static str> {
    Some(match native_event {
        "SessionStart" => "session_start",
        "SessionEnd" => "session_end",
        "UserPromptSubmit" => "user_prompt_submit",
        "PreToolUse" => "pre_tool_use",
        "PostToolUse" => "post_tool_use",
        "PermissionRequest" => "permission_request",
        "Stop" => "stop",
        "SubagentStart" => "subagent_start",
        "SubagentStop" => "subagent_stop",
        "PreCompact" => "pre_compact",
        "PostCompact" => "post_compact",
        _ => return None,
    })
}

impl LaunchHookRegistration {
    /// The entries as Codex hook entries, each with its timeout, for the
    /// launch's one `hooks={…}` override after Agent Harbor's own entries
    /// (`crate::agent_compaction::launch::codex_launch_overrides`).
    pub fn codex_entries(&self) -> Vec<CodexHookEntry> {
        self.entries
            .iter()
            .filter_map(|entry| {
                Some(CodexHookEntry {
                    event: entry.native_event,
                    label: codex_label(entry.native_event)?,
                    command: entry.command_line(),
                    timeout_secs: Some(entry.timeout_secs),
                })
            })
            .collect()
    }

    /// The Muse Code groups per event: `(event, group)`.
    pub fn muse_groups(&self) -> Vec<(&'static str, Value)> {
        self.entries
            .iter()
            .map(|entry| (entry.native_event, claude_group(entry)))
            .collect()
    }
}

/// Muse Code's `-c hooks.<Event>=[…]` settings for Agent Harbor's own groups
/// (`own`, first) and the registration's, one setting per event: a second
/// `-c` for the same event would replace the first.
pub fn muse_hook_overrides(
    own: &[(&'static str, Value)],
    registration: Option<&LaunchHookRegistration>,
) -> Vec<String> {
    let mut events: Vec<(&'static str, Vec<Value>)> = Vec::new();
    let user = registration.map(LaunchHookRegistration::muse_groups).unwrap_or_default();
    for (event, group) in own.iter().cloned().chain(user) {
        match events.iter_mut().find(|(name, _)| *name == event) {
            Some((_, groups)) => groups.push(group),
            None => events.push((event, vec![group])),
        }
    }
    events
        .into_iter()
        .map(|(event, groups)| format!("hooks.{event}={}", Value::Array(groups)))
        .collect()
}

/// The name of a session's generated extension, hooks file or plugin:
/// `agent-harbor-hooks-<first 8 characters of the session id>`.
pub fn session_artifact_name(session: &str) -> String {
    let short: String = session.chars().filter(char::is_ascii_alphanumeric).take(8).collect();
    format!("agent-harbor-hooks-{short}")
}

fn pretty(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// Gemini CLI's session-private extension: `(relative path, bytes)` for
/// `<name>/gemini-extension.json` and `<name>/hooks/hooks.json`. Gemini's
/// `timeout` is in milliseconds, and each hook carries a `name` (the hook's
/// `id`), which Gemini prints when a hook fails.
pub fn gemini_extension_files(name: &str, entries: &[ShimEntry]) -> Vec<(String, Vec<u8>)> {
    let manifest = json!({
        "name": name,
        "version": "1.0.0",
        "description": GENERATED,
    });
    let mut hooks = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        let groups: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                json!({
                    "hooks": [{
                        "type": "command",
                        "name": entry.hook_id,
                        "command": entry.command_line(),
                        "timeout": u64::from(entry.timeout_secs) * 1000,
                    }]
                })
            })
            .collect();
        hooks.insert(event.to_string(), Value::Array(groups));
    }
    vec![
        (format!("{name}/gemini-extension.json"), pretty(&manifest)),
        (
            format!("{name}/hooks/hooks.json"),
            pretty(&json!({ "hooks": hooks })),
        ),
    ]
}

/// Grok Build's hooks file (`$GROK_HOME/hooks/<name>.json`), Claude Code's
/// shape with `timeout` in seconds.
pub fn grok_hooks_file(entries: &[ShimEntry]) -> Vec<u8> {
    pretty(&claude_hooks_document(entries))
}

/// The description every generated extension and plugin manifest carries.
const GENERATED: &str =
    "Agent Harbor: this session's [agent-config] hooks (generated; removed when the session ends)";

/// Qwen Code's session-private extension
/// (`$HOME/.qwen/extensions/<name>/`): `qwen-extension.json` and
/// `hooks/hooks.json` in Claude Code's shape, `timeout` in seconds. Qwen
/// Code 0.23.4 runs an active extension's hooks after the user's own
/// (`HookRegistry.processHooksFromConfig`), with no trust step; no hook
/// carries a `name`, because Qwen collapses hooks of equal name.
pub fn qwen_extension_files(name: &str, entries: &[ShimEntry]) -> Vec<(String, Vec<u8>)> {
    let manifest = json!({
        "name": name,
        "version": "1.0.0",
        "description": GENERATED,
    });
    vec![
        (format!("{name}/qwen-extension.json"), pretty(&manifest)),
        (
            format!("{name}/hooks/hooks.json"),
            pretty(&claude_hooks_document(entries)),
        ),
    ]
}

/// Copilot CLI's hooks file (`$COPILOT_HOME/hooks/<name>.json`):
/// `{"version": 1, "hooks": {<event>: [{"type": "command", "bash",
/// "timeoutSec"}]}}`, the shape Agent Harbor's own turn hooks use there.
pub fn copilot_hooks_file(entries: &[ShimEntry]) -> Vec<u8> {
    let mut hooks = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        let handlers: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                json!({
                    "type": "command",
                    "bash": entry.command_line(),
                    "timeoutSec": entry.timeout_secs,
                })
            })
            .collect();
        hooks.insert(event.to_string(), Value::Array(handlers));
    }
    pretty(&json!({ "version": 1, "hooks": hooks }))
}

/// Cursor CLI's project `hooks.json` (`<workspace>/.cursor/hooks.json`):
/// `{"version": 1, "hooks": {<event>: [{"type": "command", "command",
/// "timeout"}]}}`, `timeout` in seconds (cursor-agent 2026.11.10 multiplies
/// it by 1000). No matcher: the shim applies the neutral one.
pub fn cursor_hooks_file(entries: &[ShimEntry]) -> Vec<u8> {
    let mut hooks = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        let handlers: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                json!({
                    "type": "command",
                    "command": entry.command_line(),
                    "timeout": entry.timeout_secs,
                })
            })
            .collect();
        hooks.insert(event.to_string(), Value::Array(handlers));
    }
    pretty(&json!({ "version": 1, "hooks": hooks }))
}

/// Goose's session-private Open Plugins plugin
/// (`$HOME/.agents/plugins/<name>/hooks/hooks.json`): Claude Code's shape,
/// `timeout` in seconds, and **no** `matcher`, because Goose skips a rule
/// whose matcher is a bare `*` (the Goose hooks guide). A plugin directory
/// needs no manifest: Goose names it after the directory.
pub fn goose_plugin_files(name: &str, entries: &[ShimEntry]) -> Vec<(String, Vec<u8>)> {
    let mut hooks = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        let groups: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                json!({
                    "hooks": [{
                        "type": "command",
                        "command": entry.command_line(),
                        "timeout": entry.timeout_secs,
                    }]
                })
            })
            .collect();
        hooks.insert(event.to_string(), Value::Array(groups));
    }
    vec![(
        format!("{name}/hooks/hooks.json"),
        pretty(&json!({ "hooks": hooks })),
    )]
}

/// Antigravity CLI's session-private plugin
/// (`$HOME/.gemini/config/plugins/<name>/`): `plugin.json` and a
/// `hooks.json` holding one named hook set, `{<name>: {"enabled": true,
/// <Event>: […]}}`. Tool events are groups (`matcher`, `hooks`), every other
/// event a flat list of handlers; `timeout` is in seconds (Antigravity's
/// embedded "Lifecycle Hooks" document, 1.5.5).
pub fn antigravity_plugin_files(name: &str, entries: &[ShimEntry]) -> Vec<(String, Vec<u8>)> {
    let manifest = json!({
        "name": name,
        "displayName": "Agent Harbor session hooks",
        "version": "1.0.0",
        "description": GENERATED,
    });
    let mut set = serde_json::Map::new();
    set.insert("enabled".to_string(), json!(true));
    for (event, list) in by_event(entries) {
        let handlers: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                let handler = json!({
                    "type": "command",
                    "command": entry.command_line(),
                    "timeout": entry.timeout_secs,
                });
                if entry.event.is_tool_event() {
                    json!({ "matcher": "*", "hooks": [handler] })
                } else {
                    handler
                }
            })
            .collect();
        set.insert(event.to_string(), Value::Array(handlers));
    }
    let mut hooks = serde_json::Map::new();
    hooks.insert(name.to_string(), Value::Object(set));
    vec![
        (format!("{name}/plugin.json"), pretty(&manifest)),
        (format!("{name}/hooks.json"), pretty(&Value::Object(hooks))),
    ]
}

/// ZCode's configuration hooks, `{"enabled": true, "events": {<Event>:
/// [{"hooks": [{"type": "process", "command", "args", "timeoutMs"}]}]}}`:
/// the `hooks` member of `~/.zcode/cli/config.json`. A `process` hook runs
/// its argv without a shell, and a group without a matcher matches every
/// tool (ZCode 3.17.2's bundled `diagnosing-hooks` skill). Rendered only:
/// ZCode has no session-private location for it (`Hooks.md` § Native
/// registration), so nothing places it.
pub fn zcode_hooks_config(entries: &[ShimEntry]) -> Vec<u8> {
    let mut events = serde_json::Map::new();
    for (event, list) in by_event(entries) {
        let groups: Vec<Value> = list
            .into_iter()
            .map(|entry| {
                let (program, args) =
                    entry.argv.split_first().map_or(("", &[][..]), |(p, a)| (p.as_str(), a));
                json!({
                    "hooks": [{
                        "type": "process",
                        "command": program,
                        "args": args,
                        "timeoutMs": u64::from(entry.timeout_secs) * 1000,
                    }]
                })
            })
            .collect();
        events.insert(event.to_string(), Value::Array(groups));
    }
    pretty(&json!({ "hooks": { "enabled": true, "events": events } }))
}

/// A JavaScript string literal (JSON's spelling is valid JavaScript).
fn js(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

/// The shared head of the generated plugins: `run(hookId, payload)` starts
/// the shim with the payload on its standard input and resolves to its exit
/// status and standard error. The argv is fixed at generation; the payload
/// is the agent's own arguments, serialized.
fn plugin_runner(entries: &[ShimEntry]) -> String {
    let argv = entries.first().map(|entry| &entry.argv[..entry.argv.len() - 1]);
    let argv: Vec<String> = argv.unwrap_or_default().iter().map(|word| js(word)).collect();
    format!(
        "import {{ spawn }} from 'node:child_process';\n\
         \n\
         const SHIM: string[] = [{}];\n\
         \n\
         // Run one hook through `ah agent-hook run`; resolves to its exit status and stderr.\n\
         const run = (hookId: string, payload: unknown): Promise<{{ status: number | null; reason: string }}> =>\n\
         \x20 new Promise((resolve) => {{\n\
         \x20   const child = spawn(SHIM[0], [...SHIM.slice(1), hookId], {{ stdio: ['pipe', 'ignore', 'pipe'] }});\n\
         \x20   let reason = '';\n\
         \x20   child.stderr.on('data', (chunk) => {{\n\
         \x20     reason += String(chunk);\n\
         \x20   }});\n\
         \x20   child.on('error', (error) => resolve({{ status: null, reason: String(error) }}));\n\
         \x20   child.on('close', (status) => resolve({{ status, reason: reason.trim() }}));\n\
         \x20   child.stdin.end(JSON.stringify(payload));\n\
         \x20 }});\n",
        argv.join(", ")
    )
}

const PLUGIN_HEADER: &str = "// Agent Harbor: this session's [agent-config] hooks, run through `ah agent-hook run`.\n\
     // Generated for one session and removed when it ends; edits have no effect on what runs.\n";

/// The OpenCode plugin (`$XDG_CONFIG_HOME/opencode/plugins/<name>.ts`).
/// Each plugin hook runs the session's hooks for it in order and throws the
/// first deny's reason, which blocks the call (measured on 1.19.5). The
/// payload is `{"hook", "input", "output"}`; `session-start` and `stop`
/// arrive through the `event` hook as `session.created` and `session.idle`.
pub fn opencode_plugin(entries: &[ShimEntry]) -> Vec<u8> {
    let mut out = String::from(PLUGIN_HEADER);
    out.push_str(&plugin_runner(entries));
    out.push_str(
        "\nconst deny = (hookId: string, reason: string): never => {\n  \
         throw new Error(reason || `denied by Agent Harbor hook ${hookId}`);\n};\n\n",
    );
    let mut plugin_hooks: BTreeMap<&str, Vec<&ShimEntry>> = BTreeMap::new();
    let mut bus_events: BTreeMap<&str, Vec<&ShimEntry>> = BTreeMap::new();
    for entry in entries {
        if entry.native_event.starts_with("session.") {
            bus_events.entry(entry.native_event).or_default().push(entry);
        } else {
            plugin_hooks.entry(entry.native_event).or_default().push(entry);
        }
    }
    out.push_str("export const AgentHarborHooks = async () => ({\n");
    for (hook, list) in &plugin_hooks {
        out.push_str(&format!(
            "  {}: async (input: unknown, output: unknown) => {{\n",
            js(hook)
        ));
        for entry in list {
            out.push_str(&format!(
                "    {{\n      const r = await run({id}, {{ hook: {hook}, input, output }});\n      \
                 if (r.status === 2) deny({id}, r.reason);\n    }}\n",
                id = js(&entry.hook_id),
                hook = js(hook),
            ));
        }
        out.push_str("  },\n");
    }
    if !bus_events.is_empty() {
        out.push_str("  event: async (input: { event?: { type?: string } }) => {\n");
        for (event, list) in &bus_events {
            out.push_str(&format!(
                "    if (input?.event?.type === {}) {{\n",
                js(event)
            ));
            for entry in list {
                out.push_str(&format!(
                    "      await run({}, {{ hook: 'event', input }});\n",
                    js(&entry.hook_id)
                ));
            }
            out.push_str("    }\n");
        }
        out.push_str("  },\n");
    }
    out.push_str("});\n");
    out.into_bytes()
}

/// The Amp plugin (`$XDG_CONFIG_HOME/amp/plugins/<name>.ts`): one handler per
/// event runs the session's hooks for it in order; on `tool.call` the first
/// deny returns `{action: "reject", message}` (the spelling is not measured,
/// so the facet keeps Amp unverified). The payload is `{"name", "event"}`.
pub fn amp_plugin(entries: &[ShimEntry]) -> Vec<u8> {
    let mut out = String::from(PLUGIN_HEADER);
    out.push_str(&plugin_runner(entries));
    out.push_str("\nexport default function (amp: any) {\n");
    for (event, list) in by_event(entries) {
        out.push_str(&format!(
            "  amp.on({}, async (event: unknown) => {{\n",
            js(event)
        ));
        for entry in list {
            out.push_str(&format!(
                "    {{\n      const r = await run({id}, {{ name: {event}, event }});\n",
                id = js(&entry.hook_id),
                event = js(event),
            ));
            if event == "tool.call" {
                out.push_str(
                    "      if (r.status === 2) return { action: 'reject', message: r.reason };\n",
                );
            }
            out.push_str("    }\n");
        }
        if event == "tool.call" {
            out.push_str("    return { action: 'allow' };\n");
        } else {
            out.push_str("    return undefined;\n");
        }
        out.push_str("  });\n");
    }
    out.push_str("}\n");
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, event: HookEvent, native: &'static str) -> ShimEntry {
        ShimEntry {
            hook_id: id.to_string(),
            event,
            native_event: native,
            argv: shim_argv("/opt/ah bin/ah", "/s/hooks/session.json", "sha256:ab", id),
            timeout_secs: 5,
        }
    }

    #[test]
    fn the_command_line_quotes_only_what_it_must() {
        let e = entry("guard", HookEvent::PreToolUse, "PreToolUse");
        assert_eq!(
            e.command_line(),
            "'/opt/ah bin/ah' agent-hook run --session /s/hooks/session.json --digest sha256:ab guard"
        );
    }

    #[test]
    fn claude_settings_keep_agent_harbors_own_groups_first() {
        let mut settings = json!({"hooks": {"PreToolUse": [{"matcher": "Agent", "hooks": [{"type": "command", "command": "own"}]}]}});
        merge_claude_settings(
            &mut settings,
            &LaunchHookRegistration {
                registration: HookRegistration::ClaudeSettingsFlag,
                entries: vec![
                    entry("guard", HookEvent::PreToolUse, "PreToolUse"),
                    entry("bye", HookEvent::SessionEnd, "SessionEnd"),
                ],
            },
        );
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "own");
        assert!(pre[1]["hooks"][0]["command"].as_str().unwrap().ends_with(" guard"));
        assert_eq!(pre[1]["hooks"][0]["timeout"], 5);
        assert!(settings["hooks"]["SessionEnd"][0].get("matcher").is_none());
    }

    #[test]
    fn muse_overrides_put_one_setting_per_event_own_first() {
        let registration = LaunchHookRegistration {
            registration: HookRegistration::MuseConfigFlag,
            entries: vec![entry("audit", HookEvent::PostToolUse, "PostToolUse")],
        };
        let own = [(
            "PostToolUse",
            json!({"matcher": ".*", "hooks": [{"type": "command", "command": "snap"}]}),
        )];
        let overrides = muse_hook_overrides(&own, Some(&registration));
        assert_eq!(overrides.len(), 1, "{overrides:?}");
        let (key, value) = overrides[0].split_once('=').unwrap();
        assert_eq!(key, "hooks.PostToolUse");
        let groups: Value = serde_json::from_str(value).unwrap();
        assert_eq!(groups[0]["hooks"][0]["command"], "snap");
        assert!(groups[1]["hooks"][0]["command"].as_str().unwrap().ends_with(" audit"));
    }

    #[test]
    fn codex_entries_carry_their_timeout_and_label() {
        let registration = LaunchHookRegistration {
            registration: HookRegistration::CodexConfigFlag,
            entries: vec![entry("bye", HookEvent::SessionEnd, "SessionEnd")],
        };
        let entries = registration.codex_entries();
        assert_eq!(entries[0].label, "session_end");
        assert_eq!(entries[0].timeout_secs, Some(5));
    }

    #[test]
    fn session_artifact_names_are_short_and_safe() {
        assert_eq!(
            session_artifact_name("1a2b3c4d-5e6f-7890"),
            "agent-harbor-hooks-1a2b3c4d"
        );
    }
}
