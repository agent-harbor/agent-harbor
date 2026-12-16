// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy configuration types (`[active-proxy]`).
//!
//! Only the asynchronous question rewrite is configured here today
//! (`specs/Active-Proxy.md` § "Asynchronous question rewrite", AP-AREQ1):
//!
//! ```toml
//! [active-proxy.rewrite-sync-questions]
//! enabled = false
//! tools = ["AskUserQuestion", "ask_question", "request_user_input"]
//! target-cmd = "fleet-ask submit-from-tool"
//! extra-args = []
//! payload = "auto"          # auto | file | heredoc
//! payload-dir = "/tmp"      # where `file` payloads go
//! ```
//!
//! Every key is optional so the table layers through the user/project/org
//! hierarchy (last writer wins per key) and the `AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS*`
//! environment overrides it key by key ([`RewriteSyncQuestionsConfig::with_env`]).
//! [`RewriteSyncQuestionsConfig::resolve`] validates the effective value and
//! [`ResolvedQuestionRewrite::proxy_args`] renders the proxy launch flags.

use serde::{Deserialize, Serialize};

/// The `[active-proxy]` table. Unknown keys are tolerated here because the
/// rest of the table (mode, plugins, rules) is specified but not built yet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct ActiveProxyConfig {
    /// `[active-proxy.rewrite-sync-questions]` (AP-AREQ1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_sync_questions: Option<RewriteSyncQuestionsConfig>,
}

/// `[active-proxy.rewrite-sync-questions]`: rewrite blocking question tool
/// calls into a shell call of an asynchronous question command.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RewriteSyncQuestionsConfig {
    /// Turn the rewrite on. Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Question tool names to rewrite. Default [`DEFAULT_QUESTION_TOOLS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// The command the rewritten shell call runs, as whitespace-separated
    /// words. Default [`DEFAULT_TARGET_CMD`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_cmd: Option<String>,
    /// Extra arguments given to `target-cmd` before `--tool`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<Vec<String>>,
    /// How the question reaches `target-cmd`. Default [`PayloadMode::Auto`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<PayloadMode>,
    /// The directory `file` payloads are written to: an absolute path both
    /// the proxy and the agent see. Default [`DEFAULT_PAYLOAD_DIR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_dir: Option<String>,
}

/// How a rewritten question's arguments reach `target-cmd`. Both keep the
/// question text out of the conversation history in any inflated form: a
/// `file` payload leaves only its path there, a heredoc the JSON as written.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum PayloadMode {
    /// `file` when the proxy runs on the agent's host (it launched the
    /// agent), else `heredoc`.
    #[default]
    Auto,
    /// The proxy writes the JSON to a `0600` file in `payload-dir`; the
    /// command passes `--payload-file <path> --unlink`.
    File,
    /// The command carries the JSON in a single-quoted here-document on
    /// `target-cmd`'s stdin.
    Heredoc,
}

impl std::str::FromStr for PayloadMode {
    type Err = RewriteConfigError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(Self::Auto),
            "file" => Ok(Self::File),
            "heredoc" => Ok(Self::Heredoc),
            _ => Err(RewriteConfigError::BadPayloadMode(value.to_string())),
        }
    }
}

impl std::fmt::Display for PayloadMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::File => "file",
            Self::Heredoc => "heredoc",
        })
    }
}

/// Where `file` payloads go when `payload-dir` is not configured.
pub const DEFAULT_PAYLOAD_DIR: &str = "/tmp";

/// The question tools rewritten when `tools` is not configured: Claude Code's
/// `AskUserQuestion`, AntiGravity's `ask_question` and Codex's
/// `request_user_input`.
pub const DEFAULT_QUESTION_TOOLS: [&str; 3] =
    ["AskUserQuestion", "ask_question", "request_user_input"];

/// The fleet adapter (operator-requests ledger R81).
pub const DEFAULT_TARGET_CMD: &str = "fleet-ask submit-from-tool";

/// `on`/`off` (also `1`/`0`, `true`/`false`, `yes`/`no`).
pub const ENV_ENABLED: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS";
/// Comma-separated tool names.
pub const ENV_TOOLS: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS_TOOLS";
/// The target command.
pub const ENV_TARGET_CMD: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS_TARGET_CMD";
/// Extra arguments joined by the ASCII unit separator (`\x1f`), so an
/// argument may contain spaces or commas.
pub const ENV_EXTRA_ARGS: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS_EXTRA_ARGS";
/// `auto` / `file` / `heredoc`.
pub const ENV_PAYLOAD: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS_PAYLOAD";
/// The `file` payload directory.
pub const ENV_PAYLOAD_DIR: &str = "AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS_PAYLOAD_DIR";

/// Why a configuration cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteConfigError {
    /// `target-cmd` is empty.
    EmptyTargetCmd,
    /// A `target-cmd` word holds a character outside [`is_plain_word`].
    UnsafeTargetWord(String),
    /// A tool name holds a character outside [`is_plain_word`], or is empty.
    UnsafeToolName(String),
    /// An extra argument contains NUL.
    NulInExtraArg,
    /// An environment value is not a recognized boolean.
    BadBoolean(String),
    /// `payload` is not `auto`, `file` or `heredoc`.
    BadPayloadMode(String),
    /// `payload-dir` is not an absolute plain path.
    BadPayloadDir(String),
}

impl std::fmt::Display for RewriteConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyTargetCmd => {
                write!(f, "active-proxy.rewrite-sync-questions.target-cmd is empty")
            }
            Self::UnsafeTargetWord(word) => write!(
                f,
                "active-proxy.rewrite-sync-questions.target-cmd word {word:?} may only contain [A-Za-z0-9_./:@%+=,-]"
            ),
            Self::UnsafeToolName(name) => write!(
                f,
                "active-proxy.rewrite-sync-questions.tools entry {name:?} may only contain [A-Za-z0-9_./:@%+=,-]"
            ),
            Self::NulInExtraArg => {
                write!(
                    f,
                    "active-proxy.rewrite-sync-questions.extra-args entry contains NUL"
                )
            }
            Self::BadBoolean(value) => write!(f, "{ENV_ENABLED}={value:?} is not on/off"),
            Self::BadPayloadMode(value) => write!(
                f,
                "active-proxy.rewrite-sync-questions.payload {value:?} is not auto, file or heredoc"
            ),
            Self::BadPayloadDir(value) => write!(
                f,
                "active-proxy.rewrite-sync-questions.payload-dir {value:?} must be an absolute path of [A-Za-z0-9_./:@%+=,-]"
            ),
        }
    }
}

impl std::error::Error for RewriteConfigError {}

/// A word that needs no shell quoting: non-empty, only `[A-Za-z0-9_./:@%+=,-]`.
pub fn is_plain_word(word: &str) -> bool {
    !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"_./:@%+=,-".contains(&b))
}

/// Parse an `on`/`off` style boolean.
pub fn parse_switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" | "" => Some(false),
        _ => None,
    }
}

impl RewriteSyncQuestionsConfig {
    /// Layer `other` on top of `self`, key by key.
    #[must_use]
    pub fn merge(mut self, other: Self) -> Self {
        if other.enabled.is_some() {
            self.enabled = other.enabled;
        }
        if other.tools.is_some() {
            self.tools = other.tools;
        }
        if other.target_cmd.is_some() {
            self.target_cmd = other.target_cmd;
        }
        if other.extra_args.is_some() {
            self.extra_args = other.extra_args;
        }
        if other.payload.is_some() {
            self.payload = other.payload;
        }
        if other.payload_dir.is_some() {
            self.payload_dir = other.payload_dir;
        }
        self
    }

    /// Layer the `AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS*` values `lookup`
    /// returns on top of `self`.
    pub fn with_env(
        self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, RewriteConfigError> {
        let enabled = match lookup(ENV_ENABLED) {
            Some(value) => Some(parse_switch(&value).ok_or(RewriteConfigError::BadBoolean(value))?),
            None => None,
        };
        let tools = lookup(ENV_TOOLS).map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect()
        });
        let extra_args = lookup(ENV_EXTRA_ARGS)
            .map(|raw| raw.split('\u{1f}').filter(|a| !a.is_empty()).map(str::to_string).collect());
        let payload = lookup(ENV_PAYLOAD).map(|value| value.parse()).transpose()?;
        Ok(self.merge(Self {
            enabled,
            tools,
            target_cmd: lookup(ENV_TARGET_CMD),
            extra_args,
            payload,
            payload_dir: lookup(ENV_PAYLOAD_DIR),
        }))
    }

    /// Validate and fill defaults. `None` when the rewrite is off.
    pub fn resolve(&self) -> Result<Option<ResolvedQuestionRewrite>, RewriteConfigError> {
        if !self.enabled.unwrap_or(false) {
            return Ok(None);
        }
        let tools: Vec<String> = match &self.tools {
            Some(tools) => tools.clone(),
            None => DEFAULT_QUESTION_TOOLS.iter().map(|t| (*t).to_string()).collect(),
        };
        if let Some(bad) = tools.iter().find(|t| !is_plain_word(t)) {
            return Err(RewriteConfigError::UnsafeToolName(bad.clone()));
        }
        let target = self.target_cmd.as_deref().unwrap_or(DEFAULT_TARGET_CMD);
        let target_cmd: Vec<String> = target.split_whitespace().map(str::to_string).collect();
        if target_cmd.is_empty() {
            return Err(RewriteConfigError::EmptyTargetCmd);
        }
        if let Some(bad) = target_cmd.iter().find(|w| !is_plain_word(w)) {
            return Err(RewriteConfigError::UnsafeTargetWord(bad.clone()));
        }
        let extra_args = self.extra_args.clone().unwrap_or_default();
        if extra_args.iter().any(|a| a.contains('\0')) {
            return Err(RewriteConfigError::NulInExtraArg);
        }
        let payload_dir = self.payload_dir.as_deref().unwrap_or(DEFAULT_PAYLOAD_DIR);
        if !payload_dir.starts_with('/') || !is_plain_word(payload_dir) {
            return Err(RewriteConfigError::BadPayloadDir(payload_dir.to_string()));
        }
        Ok(Some(ResolvedQuestionRewrite {
            tools,
            target_cmd,
            extra_args,
            payload: self.payload.unwrap_or_default(),
            payload_dir: payload_dir.to_string(),
        }))
    }
}

/// A validated, enabled question rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedQuestionRewrite {
    /// Question tool names to rewrite (each a [`is_plain_word`]).
    pub tools: Vec<String>,
    /// The target command's words (each a [`is_plain_word`]).
    pub target_cmd: Vec<String>,
    /// Extra arguments (no NUL; quoted when put in a shell command).
    pub extra_args: Vec<String>,
    /// How the payload travels.
    pub payload: PayloadMode,
    /// Absolute, plain directory for `file` payloads.
    pub payload_dir: String,
}

impl ResolvedQuestionRewrite {
    /// The `llm-api-proxy` launch flags that select this configuration.
    pub fn proxy_args(&self) -> Vec<String> {
        let mut args = vec![
            "--rewrite-sync-questions".to_string(),
            "--rewrite-sync-questions-target-cmd".to_string(),
            self.target_cmd.join(" "),
        ];
        for tool in &self.tools {
            args.push("--rewrite-sync-questions-tool".to_string());
            args.push(tool.clone());
        }
        for extra in &self.extra_args {
            args.push("--rewrite-sync-questions-extra-arg".to_string());
            args.push(extra.clone());
        }
        args.extend([
            "--rewrite-sync-questions-payload".to_string(),
            self.payload.to_string(),
            "--rewrite-sync-questions-payload-dir".to_string(),
            self.payload_dir.clone(),
        ]);
        args
    }

    /// The environment that carries this configuration to a proxy launch
    /// ([`RewriteSyncQuestionsConfig::with_env`] reads it back).
    pub fn env_exports(&self) -> Vec<(String, String)> {
        let mut env = vec![
            (ENV_ENABLED.to_string(), "on".to_string()),
            (ENV_TOOLS.to_string(), self.tools.join(",")),
            (ENV_TARGET_CMD.to_string(), self.target_cmd.join(" ")),
            (ENV_PAYLOAD.to_string(), self.payload.to_string()),
            (ENV_PAYLOAD_DIR.to_string(), self.payload_dir.clone()),
        ];
        if !self.extra_args.is_empty() {
            env.push((ENV_EXTRA_ARGS.to_string(), self.extra_args.join("\u{1f}")));
        }
        env
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn disabled_by_default() {
        assert_eq!(RewriteSyncQuestionsConfig::default().resolve(), Ok(None));
        let only_tools = RewriteSyncQuestionsConfig {
            tools: Some(vec!["X".into()]),
            ..Default::default()
        };
        assert_eq!(only_tools.resolve(), Ok(None));
    }

    #[test]
    fn enabled_fills_defaults() {
        let config = RewriteSyncQuestionsConfig {
            enabled: Some(true),
            ..Default::default()
        };
        let resolved = config.resolve().unwrap().unwrap();
        assert_eq!(resolved.tools, DEFAULT_QUESTION_TOOLS.to_vec());
        assert_eq!(resolved.target_cmd, vec!["fleet-ask", "submit-from-tool"]);
        assert!(resolved.extra_args.is_empty());
        assert_eq!(resolved.payload, PayloadMode::Auto);
        assert_eq!(resolved.payload_dir, "/tmp");
    }

    #[test]
    fn payload_mode_and_dir_are_validated() {
        let with = |payload: Option<&str>, dir: Option<&str>| {
            RewriteSyncQuestionsConfig {
                enabled: Some(true),
                ..Default::default()
            }
            .with_env(env(&[
                (ENV_PAYLOAD, payload.unwrap_or("auto")),
                (ENV_PAYLOAD_DIR, dir.unwrap_or("/tmp")),
            ]))
            .and_then(|c| c.resolve())
        };
        assert_eq!(
            with(Some("heredoc"), None).unwrap().unwrap().payload,
            PayloadMode::Heredoc
        );
        assert_eq!(
            with(Some("file"), Some("/run/ah")).unwrap().unwrap().payload_dir,
            "/run/ah"
        );
        assert!(matches!(
            with(Some("base64"), None),
            Err(RewriteConfigError::BadPayloadMode(_))
        ));
        assert!(matches!(
            with(None, Some("tmp")),
            Err(RewriteConfigError::BadPayloadDir(_))
        ));
        assert!(matches!(
            with(None, Some("/tmp/a b")),
            Err(RewriteConfigError::BadPayloadDir(_))
        ));
        let parsed: ActiveProxyConfig = toml::from_str(
            "[rewrite-sync-questions]\npayload = \"file\"\npayload-dir = \"/var/tmp\"\n",
        )
        .unwrap();
        let table = parsed.rewrite_sync_questions.unwrap();
        assert_eq!(table.payload, Some(PayloadMode::File));
        assert_eq!(table.payload_dir.as_deref(), Some("/var/tmp"));
    }

    #[test]
    fn toml_table_parses_and_rejects_unknown_keys() {
        let parsed: ActiveProxyConfig = toml::from_str(
            "[rewrite-sync-questions]\nenabled = true\ntarget-cmd = \"ah feedback create --from-tool\"\nextra-args = [\"--x y\"]\n",
        )
        .unwrap();
        let resolved = parsed.rewrite_sync_questions.unwrap().resolve().unwrap().unwrap();
        assert_eq!(
            resolved.target_cmd,
            vec!["ah", "feedback", "create", "--from-tool"]
        );
        assert_eq!(resolved.extra_args, vec!["--x y"]);
        assert!(
            toml::from_str::<ActiveProxyConfig>("[rewrite-sync-questions]\nenable = true\n")
                .is_err()
        );
    }

    #[test]
    fn env_overrides_key_by_key_and_round_trips() {
        let file = RewriteSyncQuestionsConfig {
            enabled: Some(false),
            target_cmd: Some("custom-ask".into()),
            ..Default::default()
        };
        let merged = file
            .with_env(env(&[
                (ENV_ENABLED, "on"),
                (ENV_TOOLS, "AskUserQuestion, ask_question"),
                (ENV_EXTRA_ARGS, "--a b\u{1f}--c"),
            ]))
            .unwrap();
        let resolved = merged.resolve().unwrap().unwrap();
        assert_eq!(resolved.target_cmd, vec!["custom-ask"]);
        assert_eq!(resolved.tools, vec!["AskUserQuestion", "ask_question"]);
        assert_eq!(resolved.extra_args, vec!["--a b", "--c"]);

        let exported: HashMap<String, String> = resolved.env_exports().into_iter().collect();
        let back = RewriteSyncQuestionsConfig::default()
            .with_env(|key| exported.get(key).cloned())
            .unwrap()
            .resolve()
            .unwrap()
            .unwrap();
        assert_eq!(back, resolved);
        assert_eq!(
            RewriteSyncQuestionsConfig::default().with_env(env(&[(ENV_ENABLED, "maybe")])),
            Err(RewriteConfigError::BadBoolean("maybe".into()))
        );
    }

    #[test]
    fn shell_metacharacters_are_refused_in_words() {
        for bad in ["fleet-ask;rm", "a$(b)", "x`y`", "q'z", "a|b", "a>b"] {
            let config = RewriteSyncQuestionsConfig {
                enabled: Some(true),
                target_cmd: Some(bad.into()),
                ..Default::default()
            };
            assert!(
                matches!(
                    config.resolve(),
                    Err(RewriteConfigError::UnsafeTargetWord(_))
                ),
                "{bad}"
            );
            let config = RewriteSyncQuestionsConfig {
                enabled: Some(true),
                tools: Some(vec![bad.into()]),
                ..Default::default()
            };
            assert!(
                matches!(config.resolve(), Err(RewriteConfigError::UnsafeToolName(_))),
                "{bad}"
            );
        }
        let config = RewriteSyncQuestionsConfig {
            enabled: Some(true),
            extra_args: Some(vec!["a\0b".into()]),
            ..Default::default()
        };
        assert_eq!(config.resolve(), Err(RewriteConfigError::NulInExtraArg));
    }

    #[test]
    fn proxy_args_name_every_value() {
        let resolved = RewriteSyncQuestionsConfig {
            enabled: Some(true),
            extra_args: Some(vec!["--queue".into(), "ops".into()]),
            ..Default::default()
        }
        .resolve()
        .unwrap()
        .unwrap();
        let args = resolved.proxy_args();
        assert_eq!(args[0], "--rewrite-sync-questions");
        assert_eq!(args[2], "fleet-ask submit-from-tool");
        assert_eq!(
            args.iter().filter(|a| *a == "--rewrite-sync-questions-tool").count(),
            3
        );
        assert_eq!(
            args.iter().filter(|a| *a == "--rewrite-sync-questions-extra-arg").count(),
            2
        );
    }
}
