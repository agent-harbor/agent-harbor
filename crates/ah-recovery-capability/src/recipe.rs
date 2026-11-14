// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured launch recipes and their rendering
//! (`specs/Agent-Session-Supervision.md` §6, "argument construction and
//! required model, working-directory, sandbox, approval, credential, and
//! environment preservation").
//!
//! A recipe is data: argv as typed [`ArgPart`]s and the environment as typed
//! [`EnvBinding`]s. [`LaunchRecipe::render`] turns it into a
//! [`StructuredLaunch`] (program, `Vec<OsString>` argv, environment, working
//! directory). Nothing is ever joined into a shell string, so a value
//! containing spaces or quotes is one argv element by construction.
//!
//! Two hazards remain once there is no shell, and rendering refuses rather
//! than guesses on both:
//!
//! - **A value that looks like an option.** An id or prompt beginning with `-`
//!   would be parsed as a flag by the agent's CLI. A recipe declares which of
//!   the two standard escapes its CLI accepts ([`ParserConventions`]): the
//!   joined `--flag=value` form, or `--` ending option parsing before a
//!   positional. A value that needs an escape the CLI does not declare is a
//!   [`RenderError::OptionLikeValue`].
//! - **Secrets.** The environment has no raw-secret variant. A credential is a
//!   [`SecretRef`] resolved at render time by a [`SecretResolver`] into a
//!   [`SecretValue`], whose `Debug`, `Display` and `Serialize` print only the
//!   reference, never the value. Exposing it takes an explicit call
//!   ([`SecretValue::expose`], [`StructuredLaunch::apply_to`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Which escapes for option-like values the agent's CLI parser accepts. Each
/// must be evidenced (the parser library or the CLI's own documentation);
/// `false` is the safe default and makes such values fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ParserConventions {
    /// `--flag=value` is read as the option `--flag` with value `value`.
    pub joined_option_values: bool,
    /// A bare `--` ends option parsing; every later word is positional.
    pub end_of_options: bool,
}

impl ParserConventions {
    /// Neither escape is evidenced.
    pub const UNKNOWN: Self = Self {
        joined_option_values: false,
        end_of_options: false,
    };
}

/// How a single value (a native id) is placed in argv.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValueSlot {
    /// A positional word (`codex resume <id>`).
    Positional,
    /// `<flag> <value>`, two words (`claude --resume <id>`); `<flag>=<value>`
    /// when the value is option-like and the parser accepts joined values.
    Option { flag: String },
    /// Always `<flag>=<value>` as one word (`agy --conversation=<id>`).
    Joined { flag: String },
}

/// How the recovery prompt is placed in argv.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromptSlot {
    /// A trailing positional word. With `always_end_of_options`, a `--`
    /// always precedes it (the Claude launcher's convention, so a prompt that
    /// begins with `---` is never an option); otherwise `--` is added only
    /// when the prompt is option-like.
    Positional { always_end_of_options: bool },
    /// `<flag> <prompt>` (`opencode --prompt <text>`).
    Option { flag: String },
}

/// One typed piece of argv.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArgPart {
    /// A fixed word (`resume`, `--resume`, `threads`).
    Lit { value: String },
    /// A leading subcommand that selects the agent's interactive mode, which
    /// an `ah <agent>` launcher chooses itself: goose's `session`, which its
    /// launcher replaces with `run` for one non-interactive turn. Rendered as
    /// a literal word in the direct command; left out of the arguments handed
    /// to a launcher ([`LaunchRecipe::passthrough_args`]).
    LauncherMode { value: String },
    /// The durable native session/thread/conversation id.
    NativeId { slot: ValueSlot },
    /// The model, rendered per the recipe's [`LaunchRecipe::model`].
    Model,
    /// The sandbox setting, rendered per [`LaunchRecipe::sandbox`].
    Sandbox,
    /// The approval setting, rendered per [`LaunchRecipe::approval`].
    Approval,
    /// The working directory as an option (`--cwd <path>`), for CLIs that
    /// take one. Every launch also runs in the working directory.
    Cwd { flag: String },
    /// The recovery prompt, when one is delivered through argv. Rendering a
    /// prompt for a recipe without this part is refused.
    Prompt { slot: PromptSlot },
}

impl ArgPart {
    /// A literal word.
    pub fn lit(value: &str) -> Self {
        Self::Lit {
            value: value.to_string(),
        }
    }
}

/// How one launch setting (model, sandbox or approval) survives a resume.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OptionPreservation {
    /// Passed again on the resume command line: a value as `<value_flag>
    /// <value>`, a bypass as the bare `<bypass_switch>`. A form the CLI lacks
    /// is `None`, and asking for it is refused.
    Flag {
        value_flag: Option<String>,
        bypass_switch: Option<String>,
    },
    /// Not declared: no evidence says how this setting survives a resume.
    /// Asking to preserve a value is refused rather than silently dropped.
    Undeclared { reason: String },
}

impl OptionPreservation {
    /// A value flag and no bypass switch.
    pub fn value_flag(flag: &str) -> Self {
        Self::Flag {
            value_flag: Some(flag.to_string()),
            bypass_switch: None,
        }
    }

    /// An undeclared preservation with its reason.
    pub fn undeclared(reason: &str) -> Self {
        Self::Undeclared {
            reason: reason.to_string(),
        }
    }
}

/// A requested sandbox or approval setting, in the agent's own vocabulary
/// (mapping Agent Harbor policy onto it is the launcher's job).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicySetting {
    /// A native value (`workspace-write`, `on-request`, `acceptEdits`).
    Native { value: String },
    /// Bypass the agent's own checks (Agent Harbor's sandbox contains it).
    Bypass,
}

/// A path whose value is known only on the executor that renders the launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathRole {
    /// The root of the agent's native session store (`$CLAUDE_CONFIG_DIR`,
    /// `$CODEX_HOME`, `$GROK_HOME`): it must be the store the session was
    /// written in, or the resume finds no session.
    NativeStoreRoot,
}

/// A symbolic reference to a credential held by Agent Harbor's credential
/// store. It names the credential, never contains it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretRef {
    /// Stable reference id, e.g. `agent-credential:claude`.
    pub id: String,
}

/// The value of one environment binding in a recipe. There is deliberately no
/// variant that carries a raw secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EnvValue {
    /// A non-secret literal.
    Literal { value: String },
    /// A credential, resolved at render time.
    SecretRef { reference: SecretRef },
    /// A path resolved from the render input.
    PathRef { role: PathRole },
}

/// One environment variable of a recipe.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvBinding {
    pub name: String,
    pub value: EnvValue,
    /// A required binding that cannot be resolved refuses the render; an
    /// optional one is omitted (a credential the operator holds as OAuth in
    /// the agent home instead of an API key, for example).
    pub required: bool,
}

/// A working-directory requirement of a recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CwdPolicy {
    /// The resume must run in the exact absolute directory the session was
    /// recorded in (several agents key their store by it).
    ExactRecordedDirectory,
}

/// A structured resume (or attach/status) command.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaunchRecipe {
    /// The executable name the probe resolves (`claude`, `cursor-agent`).
    pub program: String,
    pub argv: Vec<ArgPart>,
    pub env: Vec<EnvBinding>,
    pub cwd: CwdPolicy,
    pub model: OptionPreservation,
    pub sandbox: OptionPreservation,
    pub approval: OptionPreservation,
    pub parser: ParserConventions,
}

/// A credential value. `Debug`, `Display` and `Serialize` print the reference
/// it was resolved from, never the value.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue {
    reference: SecretRef,
    value: String,
}

impl SecretValue {
    /// Wrap a resolved credential.
    pub fn new(reference: SecretRef, value: impl Into<String>) -> Self {
        Self {
            reference,
            value: value.into(),
        }
    }

    /// The reference the value was resolved from.
    pub fn reference(&self) -> &SecretRef {
        &self.reference
    }

    /// The credential itself. The only way to read it; call it only where the
    /// value is handed to the spawned process.
    pub fn expose(&self) -> &str {
        &self.value
    }

    fn redacted(&self) -> String {
        format!("<redacted:{}>", self.reference.id)
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl Serialize for SecretValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.redacted())
    }
}

/// Resolves [`SecretRef`]s against Agent Harbor's credential store.
pub trait SecretResolver {
    /// The credential named by `reference`, or `None` when none is held.
    fn resolve(&self, reference: &SecretRef) -> Option<SecretValue>;
}

/// A resolver that holds no credentials.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSecrets;

impl SecretResolver for NoSecrets {
    fn resolve(&self, _reference: &SecretRef) -> Option<SecretValue> {
        None
    }
}

/// Everything a recipe needs that only the caller knows.
#[derive(Debug, Clone, Default)]
pub struct RenderInput {
    /// The durable native id to resume.
    pub native_id: Option<String>,
    /// The recorded working directory; must be absolute.
    pub cwd: PathBuf,
    /// The exact model to keep, if the session names one.
    pub model: Option<String>,
    pub sandbox: Option<PolicySetting>,
    pub approval: Option<PolicySetting>,
    /// The one recovery instruction of this generation, if any.
    pub prompt: Option<String>,
    pub paths: BTreeMap<PathRole, PathBuf>,
}

/// A rendered environment value.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum RenderedEnvValue {
    /// A literal or a path.
    Plain(String),
    /// A credential; printed as its reference only.
    Secret(SecretValue),
}

impl fmt::Debug for RenderedEnvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain(value) => fmt::Debug::fmt(value, f),
            Self::Secret(secret) => fmt::Debug::fmt(secret, f),
        }
    }
}

/// A rendered launch: program, argv words, environment and working directory.
/// Never a shell string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredLaunch {
    pub program: OsString,
    pub argv: Vec<OsString>,
    pub env: Vec<(String, RenderedEnvValue)>,
    pub cwd: PathBuf,
}

impl Serialize for StructuredLaunch {
    /// Words as JSON strings (every rendered word comes from a `String`, so
    /// nothing is lossy), secrets as their references.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct as _;
        let words: Vec<String> =
            self.argv.iter().map(|word| word.to_string_lossy().into_owned()).collect();
        let env: BTreeMap<&str, &RenderedEnvValue> =
            self.env.iter().map(|(name, value)| (name.as_str(), value)).collect();
        let mut out = serializer.serialize_struct("StructuredLaunch", 4)?;
        out.serialize_field("program", &self.program.to_string_lossy())?;
        out.serialize_field("argv", &words)?;
        out.serialize_field("env", &env)?;
        out.serialize_field("cwd", &self.cwd.to_string_lossy())?;
        out.end()
    }
}

impl StructuredLaunch {
    /// Configure `command` with this launch's argv, environment and working
    /// directory. This is where secrets are exposed, to the child only.
    pub fn apply_to(&self, command: &mut std::process::Command) {
        command.args(&self.argv);
        for (name, value) in &self.env {
            match value {
                RenderedEnvValue::Plain(value) => command.env(name, value),
                RenderedEnvValue::Secret(secret) => command.env(name, secret.expose()),
            };
        }
        command.current_dir(&self.cwd);
    }
}

impl fmt::Display for StructuredLaunch {
    /// A diagnostic rendering: each word in `{:?}` quotes so word boundaries
    /// stay visible, secrets redacted. Not meant to be pasted into a shell.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cwd={:?}", self.cwd)?;
        for (name, value) in &self.env {
            write!(f, " {name}={value:?}")?;
        }
        write!(f, " {:?}", self.program)?;
        for word in &self.argv {
            write!(f, " {word:?}")?;
        }
        Ok(())
    }
}

/// Which launch setting a [`RenderError`] concerns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Setting {
    Model,
    Sandbox,
    Approval,
}

/// Why a recipe could not be rendered. Every case fails closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum RenderError {
    /// The recipe resumes by id and none was given.
    MissingNativeId,
    /// The id does not have the identity format the capability declares.
    InvalidNativeId { reason: String },
    /// A value begins with `-` and the CLI declares no escape for its slot.
    OptionLikeValue { what: String },
    /// A prompt was given and the recipe delivers none through argv.
    PromptNotSupported,
    /// A setting was requested that the recipe cannot preserve.
    SettingNotPreservable { setting: Setting, reason: String },
    /// The working directory is not absolute.
    CwdNotAbsolute,
    /// A value contains NUL, which no argv or environment can carry.
    NulByte { what: String },
    /// A required path binding has no path in the input.
    MissingPath { role: PathRole },
    /// A required credential could not be resolved.
    MissingSecret { reference: SecretRef },
    /// The recipe places an option after `--`, where it would be positional.
    OptionAfterEndOfOptions,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingNativeId => {
                f.write_str("the recipe resumes by native id and none was given")
            }
            Self::InvalidNativeId { reason } => write!(f, "invalid native id: {reason}"),
            Self::OptionLikeValue { what } => write!(
                f,
                "the {what} begins with '-' and the agent's CLI declares no escape for it"
            ),
            Self::PromptNotSupported => {
                f.write_str("the recipe does not deliver a prompt through argv")
            }
            Self::SettingNotPreservable { setting, reason } => {
                write!(f, "cannot preserve the {setting:?} setting: {reason}")
            }
            Self::CwdNotAbsolute => f.write_str("the working directory is not absolute"),
            Self::NulByte { what } => write!(f, "the {what} contains a NUL byte"),
            Self::MissingPath { role } => write!(f, "no path given for {role:?}"),
            Self::MissingSecret { reference } => {
                write!(f, "required credential {} is not held", reference.id)
            }
            Self::OptionAfterEndOfOptions => {
                f.write_str("the recipe places an option after the end of options")
            }
        }
    }
}

impl std::error::Error for RenderError {}

/// The format a native id must have before it is placed in argv.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IdFormat {
    /// A hyphenated UUID (any version).
    Uuid,
    /// Any non-empty string without NUL, except `reserved` words the CLI
    /// reads as something other than an id (Gemini-style `--resume latest`),
    /// and, with `reject_all_digits`, pure numbers it reads as an index.
    Opaque {
        reserved: Vec<String>,
        reject_all_digits: bool,
    },
}

impl IdFormat {
    /// An opaque id with no reserved words.
    pub fn opaque() -> Self {
        Self::Opaque {
            reserved: Vec::new(),
            reject_all_digits: false,
        }
    }

    /// Check `id` against the format.
    pub fn validate(&self, id: &str) -> Result<(), RenderError> {
        let invalid = |reason: &str| RenderError::InvalidNativeId {
            reason: reason.to_string(),
        };
        if id.is_empty() {
            return Err(invalid("empty"));
        }
        if id.contains('\0') {
            return Err(RenderError::NulByte {
                what: "native id".to_string(),
            });
        }
        match self {
            Self::Uuid => {
                if is_hyphenated_uuid(id) {
                    Ok(())
                } else {
                    Err(invalid("not a hyphenated UUID"))
                }
            }
            Self::Opaque {
                reserved,
                reject_all_digits,
            } => {
                if reserved.iter().any(|word| word.eq_ignore_ascii_case(id)) {
                    return Err(invalid("a reserved word of the agent's CLI"));
                }
                if *reject_all_digits && id.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(invalid(
                        "all digits, which the agent's CLI reads as an index",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// `8-4-4-4-12` hexadecimal groups (RFC 9562 §4 string form).
fn is_hyphenated_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups.iter().all(|group| group.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Which words of a recipe [`LaunchRecipe::selection_argv`] renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// After an `ah <agent>` launcher's `--`: no mode, no prompt.
    Passthrough,
    /// The direct command, without settings.
    Direct,
}

/// Builds argv while tracking whether `--` has ended option parsing.
struct ArgvBuilder {
    words: Vec<OsString>,
    options_ended: bool,
}

impl ArgvBuilder {
    fn option_word(&mut self, word: String) -> Result<(), RenderError> {
        if self.options_ended {
            return Err(RenderError::OptionAfterEndOfOptions);
        }
        self.words.push(word.into());
        Ok(())
    }

    /// `<flag> <value>`, or `<flag>=<value>` when the value is option-like
    /// and the parser accepts joined values.
    fn option_value(
        &mut self,
        flag: &str,
        value: &str,
        what: &str,
        parser: ParserConventions,
    ) -> Result<(), RenderError> {
        reject_nul(value, what)?;
        if value.starts_with('-') {
            if !parser.joined_option_values {
                return Err(RenderError::OptionLikeValue {
                    what: what.to_string(),
                });
            }
            return self.option_word(format!("{flag}={value}"));
        }
        self.option_word(flag.to_string())?;
        // The value follows its flag; it is not itself an option, so it is
        // pushed directly even after the flag check above.
        self.words.push(value.into());
        Ok(())
    }

    /// A positional word, preceded by `--` when it is option-like (or always,
    /// with `force_end`) and the parser accepts `--`.
    fn positional(
        &mut self,
        value: &str,
        what: &str,
        force_end: bool,
        parser: ParserConventions,
    ) -> Result<(), RenderError> {
        reject_nul(value, what)?;
        let needs_end = force_end || value.starts_with('-');
        if needs_end && !self.options_ended {
            if !parser.end_of_options {
                return Err(RenderError::OptionLikeValue {
                    what: what.to_string(),
                });
            }
            self.words.push("--".into());
            self.options_ended = true;
        }
        self.words.push(value.into());
        Ok(())
    }
}

fn reject_nul(value: &str, what: &str) -> Result<(), RenderError> {
    if value.contains('\0') {
        return Err(RenderError::NulByte {
            what: what.to_string(),
        });
    }
    Ok(())
}

impl LaunchRecipe {
    /// Whether the recipe delivers a prompt through argv.
    pub fn accepts_prompt(&self) -> bool {
        self.argv.iter().any(|part| matches!(part, ArgPart::Prompt { .. }))
    }

    /// Render the recipe for `input`, validating the native id against
    /// `id_format`. Fails closed on anything it cannot place exactly.
    pub fn render(
        &self,
        id_format: &IdFormat,
        input: &RenderInput,
        secrets: &dyn SecretResolver,
    ) -> Result<StructuredLaunch, RenderError> {
        let argv = self.render_argv(id_format, input)?;
        let env = self.render_env(input, secrets)?;
        Ok(StructuredLaunch {
            program: OsString::from(&self.program),
            argv,
            env,
            cwd: input.cwd.clone(),
        })
    }

    /// The argv words of [`Self::render`] alone, for a caller that runs the
    /// agent in an environment it already holds (the operator's own, where
    /// the native store is): the same checks, the same words, no environment
    /// is resolved.
    pub fn render_argv(
        &self,
        id_format: &IdFormat,
        input: &RenderInput,
    ) -> Result<Vec<OsString>, RenderError> {
        if !input.cwd.is_absolute() {
            return Err(RenderError::CwdNotAbsolute);
        }
        let cwd_text = input.cwd.to_str().ok_or_else(|| RenderError::NulByte {
            what: "working directory (not UTF-8)".to_string(),
        })?;
        reject_nul(cwd_text, "working directory")?;
        if input.prompt.is_some() && !self.accepts_prompt() {
            return Err(RenderError::PromptNotSupported);
        }
        self.check_setting_preservable(Setting::Model, &self.model, input.model.is_some())?;
        self.check_policy_preservable(Setting::Sandbox, &self.sandbox, input.sandbox.as_ref())?;
        self.check_policy_preservable(Setting::Approval, &self.approval, input.approval.as_ref())?;
        self.check_shared_bypass(input)?;

        let mut argv = ArgvBuilder {
            words: Vec::new(),
            options_ended: false,
        };
        let mut emitted_switches: Vec<String> = Vec::new();
        for part in &self.argv {
            match part {
                ArgPart::Lit { value } | ArgPart::LauncherMode { value } => {
                    if argv.options_ended {
                        argv.words.push(value.into());
                    } else {
                        argv.option_word(value.clone())?;
                    }
                }
                ArgPart::NativeId { slot } => {
                    let id = input.native_id.as_deref().ok_or(RenderError::MissingNativeId)?;
                    id_format.validate(id)?;
                    match slot {
                        ValueSlot::Positional => {
                            argv.positional(id, "native id", false, self.parser)?
                        }
                        ValueSlot::Option { flag } => {
                            argv.option_value(flag, id, "native id", self.parser)?
                        }
                        ValueSlot::Joined { flag } => argv.option_word(format!("{flag}={id}"))?,
                    }
                }
                ArgPart::Model => {
                    if let (
                        Some(model),
                        OptionPreservation::Flag {
                            value_flag: Some(flag),
                            ..
                        },
                    ) = (&input.model, &self.model)
                    {
                        argv.option_value(flag, model, "model", self.parser)?;
                    }
                }
                ArgPart::Sandbox => self.render_policy(
                    &mut argv,
                    &self.sandbox,
                    input.sandbox.as_ref(),
                    "sandbox setting",
                    &mut emitted_switches,
                )?,
                ArgPart::Approval => self.render_policy(
                    &mut argv,
                    &self.approval,
                    input.approval.as_ref(),
                    "approval setting",
                    &mut emitted_switches,
                )?,
                ArgPart::Cwd { flag } => {
                    argv.option_value(flag, cwd_text, "working directory", self.parser)?
                }
                ArgPart::Prompt { slot } => {
                    if let Some(prompt) = input.prompt.as_deref() {
                        match slot {
                            PromptSlot::Positional {
                                always_end_of_options,
                            } => argv.positional(
                                prompt,
                                "prompt",
                                *always_end_of_options,
                                self.parser,
                            )?,
                            PromptSlot::Option { flag } => {
                                argv.option_value(flag, prompt, "prompt", self.parser)?
                            }
                        }
                    }
                }
            }
        }
        Ok(argv.words)
    }

    /// A one-line description of the direct resume command for people
    /// (capability reports): the program and the words
    /// [`Self::direct_argv`] renders, with `<id>` and `[<prompt>]` standing
    /// for the values. Never run: it is not quoted for any shell.
    pub fn template(&self) -> String {
        let mut words = vec![self.program.clone()];
        for part in &self.argv {
            match part {
                ArgPart::Lit { value } | ArgPart::LauncherMode { value } => {
                    words.push(value.clone())
                }
                ArgPart::NativeId { slot } => match slot {
                    ValueSlot::Positional => words.push("<id>".to_string()),
                    ValueSlot::Option { flag } => {
                        words.push(flag.clone());
                        words.push("<id>".to_string());
                    }
                    ValueSlot::Joined { flag } => words.push(format!("{flag}=<id>")),
                },
                ArgPart::Prompt { slot } => match slot {
                    PromptSlot::Positional {
                        always_end_of_options: true,
                    } => words.push("[-- <prompt>]".to_string()),
                    PromptSlot::Positional { .. } => words.push("[<prompt>]".to_string()),
                    PromptSlot::Option { flag } => words.push(format!("[{flag} <prompt>]")),
                },
                ArgPart::Cwd { flag } => {
                    words.push(flag.clone());
                    words.push("<cwd>".to_string());
                }
                ArgPart::Model | ArgPart::Sandbox | ArgPart::Approval => {}
            }
        }
        words.join(" ")
    }

    /// The arguments an `ah <agent>` launcher hands the agent, after its own
    /// `--`, to resume `native_id`: only the words that select the
    /// conversation (the recipe's literals and its native id, as
    /// [`Self::render`] places them). Everything else is the launcher's: it
    /// chooses the mode ([`ArgPart::LauncherMode`]), passes the model,
    /// sandbox and approval settings in its own options, runs the agent in
    /// its working directory and environment, and delivers the prompt.
    pub fn passthrough_args(
        &self,
        id_format: &IdFormat,
        native_id: &str,
    ) -> Result<Vec<String>, RenderError> {
        self.selection_argv(id_format, native_id, None, Form::Passthrough)
    }

    /// The arguments of the direct command that resumes `native_id` with
    /// `prompt` as its first turn, in the environment and working directory
    /// the caller runs it in: the recipe's mode, literals, native id and
    /// prompt, and none of its settings (the caller keeps the agent's own
    /// configured model, sandbox and approval). A recipe that names its
    /// working directory in argv ([`ArgPart::Cwd`]) needs [`Self::render`].
    pub fn direct_argv(
        &self,
        id_format: &IdFormat,
        native_id: &str,
        prompt: Option<&str>,
    ) -> Result<Vec<String>, RenderError> {
        if prompt.is_some() && !self.accepts_prompt() {
            return Err(RenderError::PromptNotSupported);
        }
        self.selection_argv(id_format, native_id, prompt, Form::Direct)
    }

    fn selection_argv(
        &self,
        id_format: &IdFormat,
        native_id: &str,
        prompt: Option<&str>,
        form: Form,
    ) -> Result<Vec<String>, RenderError> {
        let mut argv = ArgvBuilder {
            words: Vec::new(),
            options_ended: false,
        };
        for part in &self.argv {
            match part {
                ArgPart::LauncherMode { .. } if form == Form::Passthrough => {}
                ArgPart::Lit { value } | ArgPart::LauncherMode { value } => {
                    if argv.options_ended {
                        argv.words.push(value.into());
                    } else {
                        argv.option_word(value.clone())?;
                    }
                }
                ArgPart::NativeId { slot } => {
                    id_format.validate(native_id)?;
                    match slot {
                        ValueSlot::Positional => {
                            argv.positional(native_id, "native id", false, self.parser)?
                        }
                        ValueSlot::Option { flag } => {
                            argv.option_value(flag, native_id, "native id", self.parser)?
                        }
                        ValueSlot::Joined { flag } => {
                            argv.option_word(format!("{flag}={native_id}"))?
                        }
                    }
                }
                ArgPart::Prompt { slot } => {
                    if let Some(prompt) = prompt {
                        match slot {
                            PromptSlot::Positional {
                                always_end_of_options,
                            } => argv.positional(
                                prompt,
                                "prompt",
                                *always_end_of_options,
                                self.parser,
                            )?,
                            PromptSlot::Option { flag } => {
                                argv.option_value(flag, prompt, "prompt", self.parser)?
                            }
                        }
                    }
                }
                ArgPart::Cwd { .. } if form == Form::Direct => {
                    return Err(RenderError::CwdNotAbsolute);
                }
                ArgPart::Model | ArgPart::Sandbox | ArgPart::Approval | ArgPart::Cwd { .. } => {}
            }
        }
        // Every rendered word came from a `String`.
        Ok(argv.words.into_iter().map(|word| word.to_string_lossy().into_owned()).collect())
    }

    /// The environment of [`Self::render`].
    fn render_env(
        &self,
        input: &RenderInput,
        secrets: &dyn SecretResolver,
    ) -> Result<Vec<(String, RenderedEnvValue)>, RenderError> {
        let mut env = Vec::with_capacity(self.env.len());
        for binding in &self.env {
            let value = match &binding.value {
                EnvValue::Literal { value } => {
                    reject_nul(value, "environment literal")?;
                    Some(RenderedEnvValue::Plain(value.clone()))
                }
                EnvValue::PathRef { role } => match input.paths.get(role) {
                    Some(path) => {
                        let text = path.to_str().ok_or_else(|| RenderError::NulByte {
                            what: "environment path (not UTF-8)".to_string(),
                        })?;
                        reject_nul(text, "environment path")?;
                        Some(RenderedEnvValue::Plain(text.to_string()))
                    }
                    None if binding.required => {
                        return Err(RenderError::MissingPath { role: *role });
                    }
                    None => None,
                },
                EnvValue::SecretRef { reference } => match secrets.resolve(reference) {
                    Some(secret) => {
                        reject_nul(secret.expose(), "credential")?;
                        Some(RenderedEnvValue::Secret(secret))
                    }
                    None if binding.required => {
                        return Err(RenderError::MissingSecret {
                            reference: reference.clone(),
                        });
                    }
                    None => None,
                },
            };
            if let Some(value) = value {
                env.push((binding.name.clone(), value));
            }
        }
        Ok(env)
    }

    fn check_setting_preservable(
        &self,
        setting: Setting,
        preservation: &OptionPreservation,
        requested: bool,
    ) -> Result<(), RenderError> {
        if !requested {
            return Ok(());
        }
        let slot_present = self.argv.iter().any(|part| match setting {
            Setting::Model => matches!(part, ArgPart::Model),
            Setting::Sandbox => matches!(part, ArgPart::Sandbox),
            Setting::Approval => matches!(part, ArgPart::Approval),
        });
        match preservation {
            OptionPreservation::Undeclared { reason } => Err(RenderError::SettingNotPreservable {
                setting,
                reason: reason.clone(),
            }),
            OptionPreservation::Flag { .. } if !slot_present => {
                Err(RenderError::SettingNotPreservable {
                    setting,
                    reason: "the recipe's argv has no slot for it".to_string(),
                })
            }
            OptionPreservation::Flag {
                value_flag: None, ..
            } if setting == Setting::Model => Err(RenderError::SettingNotPreservable {
                setting,
                reason: "the CLI has no value flag for it".to_string(),
            }),
            OptionPreservation::Flag { .. } => Ok(()),
        }
    }

    fn check_policy_preservable(
        &self,
        setting: Setting,
        preservation: &OptionPreservation,
        requested: Option<&PolicySetting>,
    ) -> Result<(), RenderError> {
        let Some(requested) = requested else {
            return Ok(());
        };
        self.check_setting_preservable(setting, preservation, true)?;
        if let OptionPreservation::Flag {
            value_flag,
            bypass_switch,
        } = preservation
        {
            let available = match requested {
                PolicySetting::Native { .. } => value_flag.is_some(),
                PolicySetting::Bypass => bypass_switch.is_some(),
            };
            if !available {
                return Err(RenderError::SettingNotPreservable {
                    setting,
                    reason: match requested {
                        PolicySetting::Native { .. } => "the CLI has no value flag for it",
                        PolicySetting::Bypass => "the CLI has no bypass switch for it",
                    }
                    .to_string(),
                });
            }
        }
        Ok(())
    }

    /// A bypass switch named by both the sandbox and the approval setting
    /// (Codex's `--dangerously-bypass-approvals-and-sandbox`) bypasses both
    /// at once. Emitting it for a request that bypasses only one of them would
    /// silently weaken the other, so it is admitted only when both settings
    /// request a bypass; a request for one alone is refused.
    fn check_shared_bypass(&self, input: &RenderInput) -> Result<(), RenderError> {
        let (
            OptionPreservation::Flag {
                bypass_switch: Some(sandbox_switch),
                ..
            },
            OptionPreservation::Flag {
                bypass_switch: Some(approval_switch),
                ..
            },
        ) = (&self.sandbox, &self.approval)
        else {
            return Ok(());
        };
        if sandbox_switch != approval_switch {
            return Ok(());
        }
        let sandbox_bypass = matches!(input.sandbox, Some(PolicySetting::Bypass));
        let approval_bypass = matches!(input.approval, Some(PolicySetting::Bypass));
        let (setting, other) = match (sandbox_bypass, approval_bypass) {
            (true, false) => (Setting::Sandbox, "approval"),
            (false, true) => (Setting::Approval, "sandbox"),
            _ => return Ok(()),
        };
        Err(RenderError::SettingNotPreservable {
            setting,
            reason: format!(
                "the CLI's bypass switch {sandbox_switch} also bypasses the {other} setting, \
                 which was not requested"
            ),
        })
    }

    fn render_policy(
        &self,
        argv: &mut ArgvBuilder,
        preservation: &OptionPreservation,
        requested: Option<&PolicySetting>,
        what: &str,
        emitted_switches: &mut Vec<String>,
    ) -> Result<(), RenderError> {
        let (
            Some(requested),
            OptionPreservation::Flag {
                value_flag,
                bypass_switch,
            },
        ) = (requested, preservation)
        else {
            return Ok(());
        };
        match requested {
            PolicySetting::Native { value } => {
                if let Some(flag) = value_flag {
                    argv.option_value(flag, value, what, self.parser)?;
                }
            }
            PolicySetting::Bypass => {
                // One switch may bypass both sandbox and approval (Codex's
                // `--dangerously-bypass-approvals-and-sandbox`); say it once.
                if let Some(switch) = bypass_switch {
                    if !emitted_switches.contains(switch) {
                        emitted_switches.push(switch.clone());
                        argv.option_word(switch.clone())?;
                    }
                }
            }
        }
        Ok(())
    }
}
