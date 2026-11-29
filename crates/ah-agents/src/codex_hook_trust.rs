// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The user's Codex hook trust, carried into a `CODEX_HOME` Agent Harbor
//! relocates (`specs/3rd-Party-Agents/Codex.md` § "Hook trust follows a
//! relocated `CODEX_HOME`", decision Q101 of
//! `specs/Remote-LLM-Proxy-Placeholder-Logins.md`).
//!
//! Codex runs a non-managed hook only when `hooks.state.<key>.trusted_hash`
//! equals the hook's identity hash, and the key names the **absolute path of
//! the file that declares the hook**: `<source>:<event label>:<group>:
//! <handler>` (`codex-rs/hooks/src/lib.rs`, `hook_key`;
//! `codex-rs/hooks/src/engine/discovery.rs`). For the user layer the source is
//! `$CODEX_HOME/config.toml` or `$CODEX_HOME/hooks.json`, with `CODEX_HOME`
//! canonicalized (`codex-rs/utils/home-dir/src/lib.rs`).
//!
//! Some launches run Codex with a `CODEX_HOME` other than the one the user
//! reviewed their hooks in, holding the same files:
//!
//! - a remote-mode launch on a login the proxy holds runs it in a
//!   session-scoped `held-login-<id>/` that **links** every entry of the
//!   prepared configuration directory (`config.toml`, `hooks.json`, …);
//! - an isolated-home launch **copies** the user's `config.toml` into the
//!   session's `.codex`.
//!
//! Every hook the user trusted then has a new key and no state, so Codex
//! reports it as new and an interactive Codex opens "Hooks need review" at
//! start (`codex-rs/tui/src/startup_hooks_review.rs`); a non-interactive one
//! silently skips it. Answering the review there would write trust for a
//! throwaway path — through the link, into the user's real `config.toml`.
//!
//! This module re-keys the user's own trust state onto the relocated home and
//! hands it to Codex in the session-flags layer, which is per process and
//! writes nothing: as `-c hooks={state={…}}` on Codex's own command line, or,
//! for Codex bridged through `codex-acp` (decision Q127 of
//! `specs/Remote-LLM-Proxy-Placeholder-Logins.md`), in the bridge's
//! [`CODEX_ACP_CONFIG_ENV`] object, which the bridge sends with every thread
//! it opens and Codex applies in that same layer. Only the **key** moves: the
//! recorded `trusted_hash` is carried unchanged, so a hook runs only when its
//! identity is exactly the one the user trusted. A hook the user never
//! trusted, or one changed since, still needs review; hooks a repository
//! ships (project layer) are keyed by their own path and never re-keyed.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The environment variable from which the `codex-acp` bridge
/// (`@agentclientprotocol/codex-acp` 1.0 and later) reads a JSON object of
/// Codex configuration. The bridge ignores its own command-line arguments
/// (beyond `--version`, `login` and `cli`), starts Codex as `codex
/// app-server` (the binary named by `CODEX_PATH`), and sends this object as
/// the `config` of every `thread/start` it makes; Codex applies those values
/// in its session-flags layer, the one a `-c` override writes to
/// (`codex-rs/app-server-protocol`, `ThreadStartParams::config`).
pub const CODEX_ACP_CONFIG_ENV: &str = "CODEX_CONFIG";

/// The user-layer files whose hooks Codex keys by path
/// (`codex-rs/hooks/src/engine/discovery.rs`).
const USER_HOOK_SOURCE_FILES: [&str; 2] = ["config.toml", "hooks.json"];

/// The path forms Codex may have recorded for `dir`: as given and
/// canonicalized (Codex canonicalizes `CODEX_HOME`), without duplicates.
fn path_forms(dir: &Path) -> Vec<PathBuf> {
    let mut forms = vec![dir.to_path_buf()];
    if let Ok(canonical) = dir.canonicalize() {
        if !forms.contains(&canonical) {
            forms.push(canonical);
        }
    }
    forms
}

/// Split a hook-state key into its source path and the
/// `<label>:<group>:<handler>` suffix, or `None` for a key of another shape.
/// The source may itself contain `:` (a Windows drive), so the split is from
/// the right.
fn split_hook_key(key: &str) -> Option<(&str, &str)> {
    let mut parts = key.rsplitn(4, ':');
    let handler = parts.next()?;
    let group = parts.next()?;
    let label = parts.next()?;
    let source = parts.next()?;
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if source.is_empty() || label.is_empty() || !numeric(group) || !numeric(handler) {
        return None;
    }
    Some((source, &key[source.len() + 1..]))
}

/// The user's hook trust state re-keyed for a Codex running with
/// `CODEX_HOME=run_home`, whose user-layer files came from (were linked or
/// copied out of) one of `origins`.
///
/// Reads the `hooks.state` table of `run_home/config.toml` (through a link,
/// when it is one). Each entry whose source is `config.toml` or `hooks.json`
/// directly in an origin becomes an entry for the same file in `run_home`,
/// with its value unchanged. Entries Codex already has for `run_home` are
/// left to the file. A missing or unreadable `config.toml` carries nothing:
/// the hooks then stay untrusted, which is Codex's own safe default.
pub fn relocated_hook_states(run_home: &Path, origins: &[PathBuf]) -> toml::Table {
    let mut carried = toml::Table::new();
    let Ok(text) = std::fs::read_to_string(run_home.join("config.toml")) else {
        return carried;
    };
    let Ok(config) = toml::from_str::<toml::Table>(&text) else {
        tracing::debug!(
            run_home = %run_home.display(),
            "Codex config.toml does not parse; no hook trust is carried"
        );
        return carried;
    };
    let Some(states) = config
        .get("hooks")
        .and_then(|hooks| hooks.get("state"))
        .and_then(toml::Value::as_table)
    else {
        return carried;
    };
    let origin_forms: Vec<PathBuf> = origins.iter().flat_map(|origin| path_forms(origin)).collect();
    let run_forms = path_forms(run_home);
    for (key, state) in states {
        let Some((source, suffix)) = split_hook_key(key.trim()) else {
            continue;
        };
        let source = Path::new(source);
        let Some(file) = source.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !USER_HOOK_SOURCE_FILES.contains(&file) {
            continue;
        }
        let Some(parent) = source.parent() else {
            continue;
        };
        if !origin_forms.iter().any(|origin| origin == parent)
            || run_forms.iter().any(|run| run == parent)
        {
            continue;
        }
        for run in &run_forms {
            let relocated = format!("{}:{suffix}", run.join(file).display());
            if !states.contains_key(&relocated) {
                carried.entry(relocated).or_insert_with(|| state.clone());
            }
        }
    }
    carried
}

/// Whether `arg` is a Codex config-override flag taking its value as the next
/// argument (`-c key=value`, `--config key=value`).
fn is_config_flag(arg: &OsString) -> bool {
    arg == "-c" || arg == "--config"
}

/// `args` (a Codex command line, without the program) with `states` added to
/// the hook trust state Codex reads from its session-flags layer.
///
/// Codex applies a `-c` override by **replacing** the value at its dotted
/// path (`codex-rs/config/src/overrides.rs`), and the key of a state entry
/// contains dots, so the entries cannot travel as overrides of their own: a
/// second `hooks=` override would replace Agent Harbor's own (and its trust),
/// and a `hooks.state=` one would replace that trust. They are merged into
/// the **last** `-c hooks=…` override instead (the one Codex keeps), keeping
/// every entry already there; with none, `-c hooks={state={…}}` is put first,
/// where Codex takes it for any subcommand too (`codex-rs/cli/src/main.rs`,
/// `prepend_config_flags`). A `hooks=` value that does not parse is left as
/// it is and nothing is carried, rather than changing what Codex was given.
pub fn merge_hook_states_into_args(mut args: Vec<OsString>, states: &toml::Table) -> Vec<OsString> {
    if states.is_empty() {
        return args;
    }
    let hooks_value = args
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .find(|(index, arg)| {
            is_config_flag(&args[index - 1])
                && arg.to_str().is_some_and(|arg| arg.starts_with("hooks="))
        })
        .map(|(index, _)| index);
    match hooks_value {
        Some(index) => {
            let Some(merged) =
                args[index].to_str().and_then(|arg| merge_into_hooks_override(arg, states))
            else {
                tracing::warn!(
                    "Codex hooks override does not parse; the user's hook trust is not carried"
                );
                return args;
            };
            args[index] = merged.into();
        }
        None => {
            let mut hooks = toml::Table::new();
            hooks.insert("state".into(), toml::Value::Table(states.clone()));
            args.splice(
                0..0,
                [
                    OsString::from("-c"),
                    format!("hooks={}", toml::Value::Table(hooks)).into(),
                ],
            );
        }
    }
    args
}

/// The `hooks=…` override `arg` with `states` added to its `state` table
/// (existing entries win), or `None` when it does not parse.
fn merge_into_hooks_override(arg: &str, states: &toml::Table) -> Option<String> {
    let mut parsed = toml::from_str::<toml::Table>(arg).ok()?;
    let hooks = parsed.get_mut("hooks")?.as_table_mut()?;
    let state = hooks
        .entry("state")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()?;
    for (key, value) in states {
        state.entry(key.clone()).or_insert_with(|| value.clone());
    }
    Some(format!("hooks={}", toml::Value::Table(hooks.clone())))
}

/// The value of [`CODEX_ACP_CONFIG_ENV`] for a `codex-acp` bridge whose Codex
/// should also get `states`, given the value the launch would otherwise pass
/// (`existing`, `None` when the variable is unset), or `None` to leave the
/// variable as it is.
///
/// `states` go into the object's `hooks.state` table, which Codex reads from
/// its session-flags layer as it reads a `-c hooks={state={…}}` override.
/// An object the caller exported is kept: every key in it stays, and an
/// entry it already has under `hooks.state` wins over a carried one. A value
/// that is not a JSON object, or whose `hooks` or `hooks.state` is not an
/// object, or that also names a dotted `hooks.…` key (which Codex would
/// apply as an override of its own, replacing the table or being replaced
/// by it in an order nobody controls), is left alone and nothing is carried,
/// rather than changing what the bridge was given: the hooks then stay
/// untrusted, which is Codex's own safe default.
pub fn merge_hook_states_into_codex_acp_config(
    existing: Option<&OsStr>,
    states: &toml::Table,
) -> Option<OsString> {
    if states.is_empty() {
        return None;
    }
    let carried = match serde_json::to_value(states) {
        Ok(serde_json::Value::Object(carried)) => carried,
        _ => return None,
    };
    let mut config = match existing.filter(|value| !value.is_empty()) {
        None => serde_json::Map::new(),
        Some(value) => match value.to_str().map(serde_json::from_str::<serde_json::Value>) {
            Some(Ok(serde_json::Value::Object(config))) => config,
            _ => {
                tracing::warn!(
                    "{CODEX_ACP_CONFIG_ENV} is not a JSON object; the user's hook trust is not \
                     carried to the bridged Codex"
                );
                return None;
            }
        },
    };
    if config.keys().any(|key| key.starts_with("hooks.")) {
        tracing::warn!(
            "{CODEX_ACP_CONFIG_ENV} sets a dotted hooks key; the user's hook trust is not \
             carried to the bridged Codex"
        );
        return None;
    }
    let hooks = config
        .entry("hooks")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(state) = hooks.as_object_mut().map(|hooks| {
        hooks
            .entry("state")
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
    }) else {
        tracing::warn!(
            "{CODEX_ACP_CONFIG_ENV} has a hooks value that is not an object; the user's hook \
             trust is not carried to the bridged Codex"
        );
        return None;
    };
    let Some(state) = state.as_object_mut() else {
        tracing::warn!(
            "{CODEX_ACP_CONFIG_ENV} has a hooks.state value that is not an object; the user's \
             hook trust is not carried to the bridged Codex"
        );
        return None;
    };
    for (key, value) in carried {
        state.entry(key).or_insert(value);
    }
    Some(serde_json::Value::Object(config).to_string().into())
}

#[cfg(test)]
mod tests {
    //! No mocks: real directories, real links and the real TOML a Codex
    //! config holds. That Codex itself honours the carried state is shown by
    //! the real-TUI tests (`ah-cli/tests/codex_hook_trust_e2e.rs`).
    use super::*;

    fn write_config(dir: &Path, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
    }

    fn state_entry(source: &Path, suffix: &str, hash: &str) -> String {
        format!(
            "[hooks.state.{}]\ntrusted_hash = \"{hash}\"\n",
            toml::Value::String(format!("{}:{suffix}", source.display()))
        )
    }

    #[test]
    fn splits_hook_keys_from_the_right() {
        assert_eq!(
            split_hook_key("/h/.codex/hooks.json:user_prompt_submit:0:1"),
            Some(("/h/.codex/hooks.json", "user_prompt_submit:0:1"))
        );
        assert_eq!(
            split_hook_key(r"C:\h\.codex\config.toml:stop:2:0"),
            Some((r"C:\h\.codex\config.toml", "stop:2:0"))
        );
        for bad in [
            "",
            "a:b:c",
            "/x:label:g:0",
            "/x:label:0:",
            ":label:0:0",
            "/x::0:0",
        ] {
            assert_eq!(split_hook_key(bad), None, "{bad:?}");
        }
    }

    /// The held-login layout: `config.toml` and `hooks.json` linked from the
    /// user's `.codex`; each trusted entry of the user's files is carried to
    /// the session directory with its hash, and nothing else is.
    #[test]
    #[cfg(unix)]
    fn carries_the_users_trust_onto_a_linked_home() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("home/.codex");
        let origin = {
            std::fs::create_dir_all(&origin).unwrap();
            origin.canonicalize().unwrap()
        };
        let elsewhere = root.path().join("repo/.codex");
        let config = [
            state_entry(
                &origin.join("hooks.json"),
                "user_prompt_submit:0:0",
                "sha256:aa",
            ),
            state_entry(&origin.join("config.toml"), "stop:1:0", "sha256:bb"),
            // Not the user's files: a repository's, and a file of another name.
            state_entry(&elsewhere.join("hooks.json"), "stop:0:0", "sha256:cc"),
            state_entry(&origin.join("other.json"), "stop:0:0", "sha256:dd"),
            "[hooks.state.\"not a key\"]\ntrusted_hash = \"sha256:ee\"\n".to_string(),
        ]
        .concat();
        write_config(&origin, &format!("model = \"m\"\n{config}"));
        std::fs::write(origin.join("hooks.json"), "{}").unwrap();
        let run = root.path().join("relay/held-login-1");
        std::fs::create_dir_all(&run).unwrap();
        let run = run.canonicalize().unwrap();
        for name in ["config.toml", "hooks.json"] {
            std::os::unix::fs::symlink(origin.join(name), run.join(name)).unwrap();
        }

        let carried = relocated_hook_states(&run, std::slice::from_ref(&origin));
        let expected: toml::Table = toml::from_str(&format!(
            "{}{}",
            state_entry(
                &run.join("hooks.json"),
                "user_prompt_submit:0:0",
                "sha256:aa"
            ),
            state_entry(&run.join("config.toml"), "stop:1:0", "sha256:bb"),
        ))
        .unwrap();
        assert_eq!(
            toml::Value::Table(carried),
            expected["hooks"]["state"].clone(),
            "only the user's own trusted entries move"
        );
        // The user's files are untouched.
        assert!(
            std::fs::read_to_string(origin.join("config.toml"))
                .unwrap()
                .starts_with("model")
        );
    }

    /// Entries already recorded for the relocated home are the file's to
    /// decide; a home that is its own origin carries nothing; no config, or
    /// one without hook state, carries nothing.
    #[test]
    fn keeps_existing_entries_and_handles_missing_state() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("o");
        let run = root.path().join("r");
        std::fs::create_dir_all(&origin).unwrap();
        assert!(relocated_hook_states(&run, std::slice::from_ref(&origin)).is_empty());
        write_config(&run, "model = \"m\"\n");
        assert!(relocated_hook_states(&run, std::slice::from_ref(&origin)).is_empty());
        write_config(&run, "not toml = = =");
        assert!(relocated_hook_states(&run, std::slice::from_ref(&origin)).is_empty());

        let run = run.canonicalize().unwrap();
        let origin = origin.canonicalize().unwrap();
        write_config(
            &run,
            &[
                state_entry(&origin.join("hooks.json"), "stop:0:0", "sha256:old"),
                state_entry(&run.join("hooks.json"), "stop:0:0", "sha256:own"),
            ]
            .concat(),
        );
        assert!(
            relocated_hook_states(&run, std::slice::from_ref(&origin)).is_empty(),
            "the relocated home's own entry is kept, not overridden"
        );
        assert!(relocated_hook_states(&run, std::slice::from_ref(&run)).is_empty());
    }

    fn carried(key: &str, hash: &str) -> toml::Table {
        let mut entry = toml::Table::new();
        entry.insert("trusted_hash".into(), toml::Value::String(hash.into()));
        let mut states = toml::Table::new();
        states.insert(key.into(), toml::Value::Table(entry));
        states
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Merged into the last `hooks=` override, keeping its hooks and its
    /// trust; Codex parses the result as TOML with the dotted key intact.
    #[test]
    fn merges_into_the_effective_hooks_override() {
        let ours = r#"hooks={PostToolUse=[{hooks=[{type="command",command="n"}]}],state={"/<session-flags>/config.toml:post_tool_use:0:0"={trusted_hash="sha256:ah"}}}"#;
        let args = os(&["-c", "hooks={}", "--no-daemon", "--config", ours, "prompt"]);
        let states = carried("/s/held-login-1/hooks.json:stop:0:0", "sha256:user");
        let merged = merge_hook_states_into_args(args, &states);
        assert_eq!(merged.len(), 6);
        assert_eq!(
            merged[1], "hooks={}",
            "only the effective (last) override changes"
        );
        assert_eq!(merged[5], "prompt");
        let parsed: toml::Table = toml::from_str(merged[4].to_str().unwrap()).unwrap();
        let hooks = &parsed["hooks"];
        assert_eq!(
            hooks["PostToolUse"][0]["hooks"][0]["command"].as_str(),
            Some("n")
        );
        assert_eq!(
            hooks["state"]["/<session-flags>/config.toml:post_tool_use:0:0"]["trusted_hash"]
                .as_str(),
            Some("sha256:ah")
        );
        assert_eq!(
            hooks["state"]["/s/held-login-1/hooks.json:stop:0:0"]["trusted_hash"].as_str(),
            Some("sha256:user")
        );
    }

    /// With no `hooks=` override, one holding only the state goes first;
    /// nothing to carry changes nothing; an override that does not parse is
    /// left alone.
    #[test]
    fn adds_a_state_override_when_there_is_none() {
        let states = carried("/s/.codex/config.toml:stop:0:0", "sha256:user");
        let merged = merge_hook_states_into_args(os(&["exec", "--json", "hi"]), &states);
        assert_eq!(merged[0], "-c");
        assert_eq!(&merged[2..], &os(&["exec", "--json", "hi"])[..]);
        let parsed: toml::Table = toml::from_str(merged[1].to_str().unwrap()).unwrap();
        assert_eq!(
            parsed["hooks"]["state"]["/s/.codex/config.toml:stop:0:0"]["trusted_hash"].as_str(),
            Some("sha256:user")
        );

        let unchanged = os(&["-c", "model=x"]);
        assert_eq!(
            merge_hook_states_into_args(unchanged.clone(), &toml::Table::new()),
            unchanged
        );
        let broken = os(&["-c", "hooks={"]);
        assert_eq!(merge_hook_states_into_args(broken.clone(), &states), broken);
    }

    fn acp_config(value: Option<OsString>) -> serde_json::Value {
        serde_json::from_str(value.expect("a value to set").to_str().unwrap()).unwrap()
    }

    /// With no `CODEX_CONFIG` (or an empty one), the bridge is given an
    /// object holding only the carried state, which round-trips the key with
    /// its dots and colons intact; nothing to carry leaves the variable alone.
    #[test]
    fn codex_acp_config_holds_the_carried_state() {
        let states = carried(
            "/s/held-login-1/hooks.json:user_prompt_submit:0:0",
            "sha256:user",
        );
        for existing in [None, Some(OsStr::new(""))] {
            assert_eq!(
                acp_config(merge_hook_states_into_codex_acp_config(existing, &states)),
                serde_json::json!({"hooks": {"state": {
                    "/s/held-login-1/hooks.json:user_prompt_submit:0:0":
                        {"trusted_hash": "sha256:user"}
                }}}),
                "{existing:?}"
            );
        }
        assert_eq!(
            merge_hook_states_into_codex_acp_config(None, &toml::Table::new()),
            None
        );
        assert_eq!(
            merge_hook_states_into_codex_acp_config(
                Some(OsStr::new(r#"{"model":"m"}"#)),
                &toml::Table::new()
            ),
            None,
            "nothing to carry leaves an exported value alone"
        );
    }

    /// A `CODEX_CONFIG` the caller exported is kept: its other keys, its own
    /// hooks and its own trust entries stay, and an entry it already has for
    /// a carried key wins.
    #[test]
    fn codex_acp_config_keeps_the_callers_entries() {
        let mut states = carried("/s/.codex/config.toml:stop:0:0", "sha256:carried");
        states.extend(carried("/s/.codex/hooks.json:stop:0:0", "sha256:user"));
        let exported = serde_json::json!({
            "model": "gpt-x",
            "features": {"web_search": true},
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "c"}]}],
                "state": {
                    "/s/.codex/config.toml:stop:0:0": {"trusted_hash": "sha256:callers"},
                    "/elsewhere/hooks.json:stop:0:0": {"trusted_hash": "sha256:other"},
                },
            },
        });
        let merged = acp_config(merge_hook_states_into_codex_acp_config(
            Some(OsStr::new(&exported.to_string())),
            &states,
        ));
        let mut expected = exported.clone();
        expected["hooks"]["state"]["/s/.codex/hooks.json:stop:0:0"] =
            serde_json::json!({"trusted_hash": "sha256:user"});
        assert_eq!(merged, expected);

        // An object without hooks, or with hooks but no state, gains them.
        let merged = acp_config(merge_hook_states_into_codex_acp_config(
            Some(OsStr::new(r#"{"model":"m","hooks":{"Stop":[]}}"#)),
            &carried("/s/.codex/hooks.json:stop:0:0", "sha256:user"),
        ));
        assert_eq!(
            merged,
            serde_json::json!({"model": "m", "hooks": {"Stop": [], "state": {
                "/s/.codex/hooks.json:stop:0:0": {"trusted_hash": "sha256:user"}
            }}})
        );
    }

    /// A value that is not a JSON object, a `hooks` or `hooks.state` that is
    /// not an object, and a dotted `hooks.…` key are left alone.
    #[test]
    fn codex_acp_config_leaves_a_value_it_cannot_merge_into_alone() {
        let states = carried("/s/.codex/hooks.json:stop:0:0", "sha256:user");
        for exported in [
            "not json",
            "{",
            "[1, 2]",
            "\"hooks\"",
            "42",
            "null",
            r#"{"hooks": 1}"#,
            r#"{"hooks": [1]}"#,
            r#"{"hooks": {"state": "x"}}"#,
            r#"{"hooks.state": {}}"#,
            r#"{"hooks.state./a:b:0:0": {"trusted_hash": "x"}}"#,
        ] {
            assert_eq!(
                merge_hook_states_into_codex_acp_config(Some(OsStr::new(exported)), &states),
                None,
                "{exported:?}"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            assert_eq!(
                merge_hook_states_into_codex_acp_config(
                    Some(OsStr::from_bytes(b"{\"m\":\"\xff\"}")),
                    &states
                ),
                None,
                "a value that is not UTF-8"
            );
        }
    }
}
