// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration-registered workflow commands and integration actions a
//! durable operation may invoke (`specs/Graph-Workflows.md` §"Shared operation
//! API", milestone GW2).
//!
//! A `workflow` operation names a COMMAND and an `integration` operation names
//! an ACTION; neither names a program path, a URL or a credential. Those are
//! fixed here, by the operator, in the server configuration:
//!
//! ```toml
//! [operations.workflow-commands.lint-report]
//! program = "/opt/tools/lint-report.sh"
//! interpreter = "bash"          # optional: run the program with it
//! args = ["--json"]
//! idempotent = true
//! timeout-seconds = 600
//! output-schema = { type = "object", required = ["findings"] }
//!
//! [operations.integration-actions.notify-n8n]
//! url = "https://n8n.example.com/webhook/7f1d"
//! method = "POST"
//! bearer-token-env = "N8N_WEBHOOK_TOKEN"
//! idempotency-key-header = "Idempotency-Key"
//! idempotent = true             # the receiver performs once per key
//! reconcile-url = "https://n8n.example.com/webhook/7f1d/status/{idempotencyKey}"
//! ```
//!
//! That is the authority model of `Graph-Workflows.md` ("Registration and
//! activation use ordinary configuration authority; a repository file alone
//! does not authorize execution") and of `Trigger-Bindings.md` ("payload
//! fields cannot select credentials, replace code, or route to another
//! tenant"): a request chooses among what was registered and supplies only a
//! payload. A prompt-injected Manager can therefore neither point the executor
//! at an arbitrary binary nor point the server at an arbitrary URL.
//!
//! Each entry has a PIN ([`PinnedExecution`]): the digest of the command's
//! program file, or of the action's canonical configuration. An operation
//! records the pin when it is created, and the execution refuses to run if
//! what it would run no longer matches it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_api_contract::workflow::{
    ContractError, ContractErrorCode, PinnedExecution, ScriptInterpreter, bytes_digest,
    content_digest,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// The largest registered program file the server reads to pin it.
pub const MAX_REGISTERED_PROGRAM_BYTES: u64 = 16 * 1024 * 1024;
/// The default response-body limit of an integration action.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;
/// The default timeout of an integration action's HTTP request.
pub const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(30);
/// The default retention of a buffered wait event.
pub const DEFAULT_WAIT_EVENT_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The default number of unconsumed wait events one task may buffer.
pub const DEFAULT_WAIT_EVENT_BUFFER: usize = 1024;
/// The placeholder a reconciliation URL carries for the idempotency key.
pub const IDEMPOTENCY_KEY_PLACEHOLDER: &str = "{idempotencyKey}";

/// `[operations]` in the server configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct OperationsConfig {
    pub workflow_commands: BTreeMap<String, RegisteredWorkflowCommand>,
    pub integration_actions: BTreeMap<String, RegisteredIntegrationAction>,
    /// How long a buffered wait event stays discoverable.
    pub wait_event_retention: Duration,
    /// How many unconsumed wait events one task may buffer.
    pub wait_event_buffer: usize,
    /// The `PATH` this executor's executions run with (`execution-path`) —
    /// and so the script interpreters it can run and advertises
    /// ([`crate::operation_execution::available_interpreters`]). `None`: the
    /// executor's own `PATH`.
    pub execution_path: Option<String>,
}

impl Default for OperationsConfig {
    fn default() -> Self {
        Self {
            workflow_commands: BTreeMap::new(),
            integration_actions: BTreeMap::new(),
            wait_event_retention: DEFAULT_WAIT_EVENT_RETENTION,
            wait_event_buffer: DEFAULT_WAIT_EVENT_BUFFER,
            execution_path: None,
        }
    }
}

/// The `PATH` an execution gets when neither the registry nor the executor
/// names one.
const DEFAULT_EXECUTION_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

impl OperationsConfig {
    /// The `PATH` executions run with: the configured `execution-path`, else
    /// the executor's own.
    pub fn execution_path(&self) -> String {
        self.execution_path.clone().unwrap_or_else(|| {
            std::env::var("PATH").unwrap_or_else(|_| DEFAULT_EXECUTION_PATH.to_string())
        })
    }
}

/// A workflow command an operator registered.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredWorkflowCommand {
    /// Absolute path of the program (or of the script `interpreter` runs).
    pub program: PathBuf,
    pub interpreter: Option<ScriptInterpreter>,
    /// Fixed leading arguments; a request's `args` follow them.
    pub args: Vec<String>,
    pub description: Option<String>,
    /// Whether running the command again after an interrupted run is safe.
    pub idempotent: bool,
    pub timeout: Option<Duration>,
    pub input_schema: Option<Value>,
    pub output_schema: Option<Value>,
}

/// The HTTP methods an integration action may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionMethod {
    Post,
    Put,
    Patch,
    Delete,
}

impl ActionMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "PATCH" => Some(Self::Patch),
            "DELETE" => Some(Self::Delete),
            _ => None,
        }
    }
}

/// An outbound HTTP integration action an operator registered.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredIntegrationAction {
    pub url: url::Url,
    pub method: ActionMethod,
    /// Static request headers (never a credential: see `bearer_token_env`).
    pub headers: BTreeMap<String, String>,
    /// The environment variable of the server process holding the bearer
    /// token sent as `Authorization`. Read when the action is performed and
    /// never stored on an operation, logged or returned.
    pub bearer_token_env: Option<String>,
    /// The header carrying the operation's idempotency key (the operation id,
    /// the same on every attempt) with every request.
    pub idempotency_key_header: Option<String>,
    /// The operator's declaration that the receiver performs the effect at
    /// most once per idempotency key, so re-sending after an ambiguous outcome
    /// is safe. Requires `idempotency_key_header`.
    pub idempotent: bool,
    /// A GET the server issues to learn whether an effect whose outcome is
    /// unknown was performed: `200` performed (its body is the result body),
    /// `404` not performed. `{idempotencyKey}` is replaced by the key, which
    /// the receiver learned from `idempotency_key_header`.
    pub reconcile_url: Option<String>,
    pub timeout: Duration,
    pub max_response_bytes: usize,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub output_schema: Option<Value>,
}

impl RegisteredIntegrationAction {
    /// Whether the registration lets an ambiguous effect be recovered at all.
    pub fn recoverable(&self) -> bool {
        self.idempotent || self.reconcile_url.is_some()
    }

    /// The action's pin: the digest of its canonical configuration. The
    /// bearer token's VALUE is not part of it (rotating a credential is not a
    /// new action); the variable's name is.
    pub fn pin(&self, name: &str) -> PinnedExecution {
        let canonical = json!({
            "url": self.url.as_str(),
            "method": self.method.as_str(),
            "headers": self.headers,
            "bearerTokenEnv": self.bearer_token_env,
            "idempotencyKeyHeader": self.idempotency_key_header,
            "idempotent": self.idempotent,
            "reconcileUrl": self.reconcile_url,
            "timeoutMillis": u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX),
            "maxResponseBytes": self.max_response_bytes,
        });
        PinnedExecution {
            name: name.to_string(),
            digest: content_digest(&canonical),
            interpreter: None,
            idempotent: self.idempotent,
            output_schema: self.output_schema.clone(),
        }
    }
}

impl RegisteredWorkflowCommand {
    /// Read the program and pin its digest.
    ///
    /// A program that cannot be read, is not a regular file, or exceeds
    /// [`MAX_REGISTERED_PROGRAM_BYTES`] is `asset_unavailable`: the
    /// registration names something the server cannot pin, so nothing would
    /// know what ran.
    pub fn pin(&self, name: &str) -> Result<PinnedExecution, ContractError> {
        let digest = program_digest(&self.program).map_err(|reason| {
            ContractError::new(
                ContractErrorCode::AssetUnavailable,
                format!("registered workflow command '{name}' cannot be pinned: {reason}"),
            )
            .with_field("command")
        })?;
        Ok(PinnedExecution {
            name: name.to_string(),
            digest,
            interpreter: self.interpreter.map(|interpreter| interpreter.as_str().to_string()),
            idempotent: self.idempotent,
            output_schema: self.output_schema.clone(),
        })
    }
}

/// `sha256:<hex>` of a registered program file's bytes.
pub fn program_digest(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > MAX_REGISTERED_PROGRAM_BYTES {
        return Err(format!(
            "{} is {} bytes; the limit is {MAX_REGISTERED_PROGRAM_BYTES}",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(bytes_digest(&bytes))
}

impl OperationsConfig {
    /// The registered command `name`, or `not_registered`.
    pub fn workflow_command(
        &self,
        name: &str,
    ) -> Result<&RegisteredWorkflowCommand, ContractError> {
        self.workflow_commands.get(name).ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::NotRegistered,
                format!(
                    "no workflow command named '{name}' is registered in this server's \
                     configuration ([operations.workflow-commands]); registering one is an \
                     operator's configuration change"
                ),
            )
            .with_field("command")
            .with_supported(self.workflow_commands.keys().cloned().collect())
        })
    }

    /// The registered action `name`, or `not_registered`.
    pub fn integration_action(
        &self,
        name: &str,
    ) -> Result<&RegisteredIntegrationAction, ContractError> {
        self.integration_actions.get(name).ok_or_else(|| {
            ContractError::new(
                ContractErrorCode::NotRegistered,
                format!(
                    "no integration action named '{name}' is registered in this server's \
                     configuration ([operations.integration-actions]); registering one is an \
                     operator's configuration change"
                ),
            )
            .with_field("action")
            .with_supported(self.integration_actions.keys().cloned().collect())
        })
    }

    /// Build the registry from its TOML section, refusing anything invalid
    /// rather than registering part of it: a half-understood registration is
    /// authority nobody granted.
    pub fn from_toml(section: &TomlOperationsConfig) -> Result<Self, String> {
        let mut config = Self::default();
        if let Some(seconds) = section.wait_event_retention_seconds {
            if seconds == 0 {
                return Err("operations.wait-event-retention-seconds must be positive".into());
            }
            config.wait_event_retention = Duration::from_secs(seconds);
        }
        if let Some(buffer) = section.wait_event_buffer {
            if buffer == 0 {
                return Err("operations.wait-event-buffer must be positive".into());
            }
            config.wait_event_buffer = buffer;
        }
        if let Some(path) = section.execution_path.as_ref() {
            if path.trim().is_empty() {
                return Err("operations.execution-path must name at least one directory".into());
            }
            config.execution_path = Some(path.clone());
        }
        for (name, entry) in &section.workflow_commands {
            validate_name("operations.workflow-commands", name)?;
            config.workflow_commands.insert(name.clone(), entry.validate(name)?);
        }
        for (name, entry) in &section.integration_actions {
            validate_name("operations.integration-actions", name)?;
            config.integration_actions.insert(name.clone(), entry.validate(name)?);
        }
        Ok(config)
    }
}

impl OperationsConfig {
    /// The registered workflow commands as an organization's executor
    /// advertises them (`specs/Graph-Workflows.md`, "Operation executions on
    /// an organization's executor"), each with its program's current digest.
    /// A command whose program cannot be pinned is left out (and logged): an
    /// executor never offers what it could not verify before running.
    pub fn advertised_workflow_commands(
        &self,
    ) -> BTreeMap<String, ah_executor_control_proto::AdvertisedWorkflowCommand> {
        let mut advertised = BTreeMap::new();
        for (name, command) in &self.workflow_commands {
            match program_digest(&command.program) {
                Ok(digest) => {
                    advertised.insert(
                        name.clone(),
                        ah_executor_control_proto::AdvertisedWorkflowCommand {
                            digest,
                            interpreter: command
                                .interpreter
                                .map(|interpreter| interpreter.as_str().to_string()),
                            idempotent: command.idempotent,
                            timeout_seconds: command.timeout.map(|timeout| timeout.as_secs()),
                            input_schema: command.input_schema.clone(),
                            output_schema: command.output_schema.clone(),
                            description: command.description.clone(),
                        },
                    );
                }
                Err(reason) => {
                    tracing::warn!(
                        command = %name,
                        %reason,
                        "not advertising a workflow command whose program cannot be pinned"
                    );
                }
            }
        }
        advertised
    }

    /// The `operations.program` capability (Executor-Enrollment §6.8) of an
    /// executor that runs operation programs with this registry: its workflow
    /// commands ([`Self::advertised_workflow_commands`]), one
    /// `<name>@<digest>` pin per command, and the script interpreters it can
    /// run ([`crate::operation_execution::available_interpreters`]), which
    /// placement matches.
    pub fn operation_program_feature(
        &self,
    ) -> ah_domain_types::executor_features::FeatureDescriptor {
        use ah_domain_types::executor_features::{
            FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
        };
        use ah_executor_control_proto::{
            OPERATION_PROGRAM_FEATURE_VERSION, WORKFLOW_COMMANDS_ATTRIBUTE,
            WORKFLOW_PINS_ATTRIBUTE, workflow_pin,
        };
        let commands = self.advertised_workflow_commands();
        let pins: Vec<Value> = commands
            .iter()
            .map(|(name, command)| Value::String(workflow_pin(name, &command.digest)))
            .collect();
        let mut attributes = BTreeMap::new();
        attributes.insert(
            WORKFLOW_COMMANDS_ATTRIBUTE.to_string(),
            serde_json::to_value(&commands).unwrap_or_else(|_| json!({})),
        );
        attributes.insert(WORKFLOW_PINS_ATTRIBUTE.to_string(), Value::Array(pins));
        attributes.insert(
            ah_executor_control_proto::INTERPRETERS_ATTRIBUTE.to_string(),
            Value::Array(
                crate::operation_execution::available_interpreters(self)
                    .into_iter()
                    .map(|interpreter| Value::String(interpreter.as_str().to_string()))
                    .collect(),
            ),
        );
        FeatureDescriptor {
            name: canonical::OPERATIONS_PROGRAM.clone(),
            version: OPERATION_PROGRAM_FEATURE_VERSION.to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    /// An executor's own operation registry: the `[operations]` table of the
    /// TOML file its enrollment names (`operations-config`). Only
    /// `workflow-commands` and the `execution-path` its executions run with
    /// belong there — an executor performs no integration actions and holds
    /// no wait-event buffer — so anything else is refused rather than
    /// silently ignored.
    pub fn executor_registry_from_toml_str(contents: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ExecutorFile {
            #[serde(default)]
            operations: TomlOperationsConfig,
        }
        let file: ExecutorFile = toml::from_str(contents)
            .map_err(|err| format!("the executor's operations configuration: {err}"))?;
        let section = &file.operations;
        if !section.integration_actions.is_empty()
            || section.wait_event_retention_seconds.is_some()
            || section.wait_event_buffer.is_some()
            || section.execution_lease_seconds.is_some()
            || section.progress_interval_millis.is_some()
        {
            return Err(
                "an executor's [operations] registers only workflow-commands; integration \
                 actions, wait-event settings, the execution lease and the progress interval \
                 are the server's"
                    .to_string(),
            );
        }
        Self::from_toml(section)
    }

    /// [`Self::executor_registry_from_toml_str`] of the file at `path`.
    pub fn load_executor_registry(path: &Path) -> Result<Self, String> {
        let contents = std::fs::read_to_string(path)
            .map_err(|err| format!("read {}: {err}", path.display()))?;
        Self::executor_registry_from_toml_str(&contents)
            .map_err(|err| format!("{}: {err}", path.display()))
    }
}

/// The pin of workflow command `name` as an organization's executor
/// advertised it.
pub fn pin_advertised(
    name: &str,
    advertised: &ah_executor_control_proto::AdvertisedWorkflowCommand,
) -> PinnedExecution {
    PinnedExecution {
        name: name.to_string(),
        digest: advertised.digest.clone(),
        interpreter: advertised.interpreter.clone(),
        idempotent: advertised.idempotent,
        output_schema: advertised.output_schema.clone(),
    }
}

/// A registered name: what a request writes in `command`/`action`, so it uses
/// the operation key alphabet minus the path separators.
fn validate_name(section: &str, name: &str) -> Result<(), String> {
    let valid_start = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let valid_rest =
        name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if name.len() > 100 || !valid_start || !valid_rest {
        return Err(format!(
            "{section}.{name}: a registered name is 1..=100 characters of [A-Za-z0-9._-] starting \
             with a letter or digit"
        ));
    }
    Ok(())
}

fn validate_schema(context: &str, schema: Option<&Value>) -> Result<(), String> {
    if let Some(schema) = schema {
        crate::output_schema::compile(schema)
            .map_err(|err| format!("{context} is not a valid JSON Schema: {err}"))?;
    }
    Ok(())
}

/// A header name per RFC 9110 §5.1 (a token) and a value with no line break.
fn validate_header(context: &str, name: &str, value: &str) -> Result<(), String> {
    let token = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if !token {
        return Err(format!(
            "{context}: '{name}' is not a valid HTTP header name"
        ));
    }
    if value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err(format!(
            "{context}: header '{name}' has a line break in its value"
        ));
    }
    Ok(())
}

/// `[operations]` as written in the TOML file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TomlOperationsConfig {
    pub wait_event_retention_seconds: Option<u64>,
    pub wait_event_buffer: Option<usize>,
    /// [`crate::config::ServerConfig::operation_execution_lease`], in seconds.
    pub execution_lease_seconds: Option<u64>,
    /// [`crate::config::ServerConfig::operation_progress_interval`], in
    /// milliseconds.
    pub progress_interval_millis: Option<u64>,
    /// [`OperationsConfig::execution_path`]: the `PATH` executions run with.
    pub execution_path: Option<String>,
    #[serde(default)]
    pub workflow_commands: BTreeMap<String, TomlWorkflowCommand>,
    #[serde(default)]
    pub integration_actions: BTreeMap<String, TomlIntegrationAction>,
}

/// `[operations.workflow-commands.<name>]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TomlWorkflowCommand {
    pub program: PathBuf,
    pub interpreter: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub idempotent: bool,
    pub timeout_seconds: Option<u64>,
    pub input_schema: Option<Value>,
    pub output_schema: Option<Value>,
}

impl TomlWorkflowCommand {
    fn validate(&self, name: &str) -> Result<RegisteredWorkflowCommand, String> {
        let context = format!("operations.workflow-commands.{name}");
        if !self.program.is_absolute()
            || self
                .program
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(format!(
                "{context}.program must be an absolute path with no '..' component"
            ));
        }
        let interpreter = match self.interpreter.as_deref() {
            None => None,
            Some(value) => Some(
                ScriptInterpreter::ALL
                    .into_iter()
                    .find(|interpreter| interpreter.as_str() == value)
                    .ok_or_else(|| {
                        format!(
                            "{context}.interpreter '{value}' is not one of node, python, bash, sh"
                        )
                    })?,
            ),
        };
        if self.args.iter().any(|arg| arg.contains('\0')) {
            return Err(format!("{context}.args may not contain NUL"));
        }
        if self.timeout_seconds == Some(0) {
            return Err(format!("{context}.timeout-seconds must be positive"));
        }
        validate_schema(
            &format!("{context}.input-schema"),
            self.input_schema.as_ref(),
        )?;
        validate_schema(
            &format!("{context}.output-schema"),
            self.output_schema.as_ref(),
        )?;
        Ok(RegisteredWorkflowCommand {
            program: self.program.clone(),
            interpreter,
            args: self.args.clone(),
            description: self.description.clone(),
            idempotent: self.idempotent,
            timeout: self.timeout_seconds.map(Duration::from_secs),
            input_schema: self.input_schema.clone(),
            output_schema: self.output_schema.clone(),
        })
    }
}

/// `[operations.integration-actions.<name>]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TomlIntegrationAction {
    pub url: String,
    pub method: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub bearer_token_env: Option<String>,
    pub idempotency_key_header: Option<String>,
    #[serde(default)]
    pub idempotent: bool,
    pub reconcile_url: Option<String>,
    pub timeout_seconds: Option<u64>,
    pub max_response_bytes: Option<usize>,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub output_schema: Option<Value>,
}

fn parse_http_url(context: &str, raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw).map_err(|err| format!("{context}: '{raw}': {err}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!(
            "{context}: '{raw}' must be an http(s) URL with a host"
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "{context}: '{raw}' embeds credentials; use bearer-token-env instead"
        ));
    }
    Ok(parsed)
}

impl TomlIntegrationAction {
    fn validate(&self, name: &str) -> Result<RegisteredIntegrationAction, String> {
        let context = format!("operations.integration-actions.{name}");
        let url = parse_http_url(&format!("{context}.url"), &self.url)?;
        let method = match self.method.as_deref() {
            None => ActionMethod::Post,
            Some(value) => ActionMethod::parse(value).ok_or_else(|| {
                format!("{context}.method '{value}' is not one of POST, PUT, PATCH, DELETE")
            })?,
        };
        for (header, value) in &self.headers {
            validate_header(&format!("{context}.headers"), header, value)?;
            if header.eq_ignore_ascii_case("authorization") {
                return Err(format!(
                    "{context}.headers may not carry Authorization; name the variable holding \
                     the token in bearer-token-env"
                ));
            }
        }
        if let Some(variable) = self.bearer_token_env.as_deref() {
            let valid =
                variable.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && variable.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(format!(
                    "{context}.bearer-token-env '{variable}' is not an environment variable name"
                ));
            }
        }
        if let Some(header) = self.idempotency_key_header.as_deref() {
            validate_header(&format!("{context}.idempotency-key-header"), header, "")?;
        }
        // Both recoveries rest on the receiver knowing the key: a receiver
        // that never saw it can neither deduplicate on it nor be asked about
        // it.
        if self.idempotent && self.idempotency_key_header.is_none() {
            return Err(format!(
                "{context}.idempotent declares the receiver deduplicates on the idempotency key, \
                 which needs idempotency-key-header to send it"
            ));
        }
        if self.reconcile_url.is_some() && self.idempotency_key_header.is_none() {
            return Err(format!(
                "{context}.reconcile-url looks the effect up by its idempotency key, which needs \
                 idempotency-key-header to send it"
            ));
        }
        if let Some(reconcile) = self.reconcile_url.as_deref() {
            // Validated with the placeholder filled, as it will be sent.
            parse_http_url(
                &format!("{context}.reconcile-url"),
                &reconcile.replace(IDEMPOTENCY_KEY_PLACEHOLDER, "op_0"),
            )?;
        }
        if self.timeout_seconds == Some(0) {
            return Err(format!("{context}.timeout-seconds must be positive"));
        }
        if self.max_response_bytes == Some(0) {
            return Err(format!("{context}.max-response-bytes must be positive"));
        }
        validate_schema(
            &format!("{context}.input-schema"),
            self.input_schema.as_ref(),
        )?;
        validate_schema(
            &format!("{context}.output-schema"),
            self.output_schema.as_ref(),
        )?;
        Ok(RegisteredIntegrationAction {
            url,
            method,
            headers: self.headers.clone(),
            bearer_token_env: self.bearer_token_env.clone(),
            idempotency_key_header: self.idempotency_key_header.clone(),
            idempotent: self.idempotent,
            reconcile_url: self.reconcile_url.clone(),
            timeout: self
                .timeout_seconds
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_ACTION_TIMEOUT),
            max_response_bytes: self.max_response_bytes.unwrap_or(DEFAULT_MAX_RESPONSE_BYTES),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            output_schema: self.output_schema.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(toml_text: &str) -> Result<OperationsConfig, String> {
        #[derive(Deserialize)]
        struct Root {
            operations: TomlOperationsConfig,
        }
        let root: Root = toml::from_str(toml_text).map_err(|err| err.to_string())?;
        OperationsConfig::from_toml(&root.operations)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_registry_parses_commands_actions_and_limits() {
        let config = parse(
            r#"
            [operations]
            wait-event-retention-seconds = 60
            wait-event-buffer = 3

            [operations.workflow-commands.lint-report]
            program = "/opt/tools/lint.sh"
            interpreter = "bash"
            args = ["--json"]
            idempotent = true
            timeout-seconds = 30
            output-schema = { type = "object", required = ["findings"] }

            [operations.integration-actions.notify]
            url = "http://127.0.0.1:5678/webhook/x"
            method = "put"
            headers = { "X-Source" = "agent-harbor" }
            bearer-token-env = "N8N_TOKEN"
            idempotency-key-header = "Idempotency-Key"
            idempotent = true
            reconcile-url = "http://127.0.0.1:5678/lookup/{idempotencyKey}"
            "#,
        )
        .unwrap();
        assert_eq!(config.wait_event_retention, Duration::from_secs(60));
        assert_eq!(config.wait_event_buffer, 3);
        let command = config.workflow_command("lint-report").unwrap();
        assert_eq!(command.interpreter, Some(ScriptInterpreter::Bash));
        assert!(command.idempotent);
        assert_eq!(
            command.output_schema.as_ref().unwrap()["required"][0],
            "findings"
        );
        let action = config.integration_action("notify").unwrap();
        assert_eq!(action.method, ActionMethod::Put);
        assert!(action.recoverable());
        assert_eq!(action.timeout, DEFAULT_ACTION_TIMEOUT);
        // The pin moves with the configuration, never with the token's value.
        let pin = action.pin("notify");
        let mut moved = action.clone();
        moved.url = url::Url::parse("http://127.0.0.1:5678/webhook/other").unwrap();
        assert_ne!(moved.pin("notify").digest, pin.digest);
        assert!(pin.idempotent);

        let err = config.workflow_command("missing").unwrap_err();
        assert_eq!(err.error, ContractErrorCode::NotRegistered);
        assert_eq!(err.context.field.as_deref(), Some("command"));
        assert_eq!(err.context.supported, vec!["lint-report".to_string()]);
        let err = config.integration_action("missing").unwrap_err();
        assert_eq!(err.context.field.as_deref(), Some("action"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn invalid_registrations_are_refused_whole() {
        for (bad, why) in [
            (
                "[operations.workflow-commands.x]\nprogram = \"relative.sh\"",
                "absolute",
            ),
            (
                "[operations.workflow-commands.x]\nprogram = \"/a/../b\"",
                "absolute",
            ),
            (
                "[operations.workflow-commands.x]\nprogram = \"/a\"\ninterpreter = \"perl\"",
                "interpreter",
            ),
            (
                "[operations.workflow-commands.\"bad/name\"]\nprogram = \"/a\"",
                "registered name",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"file:///etc/passwd\"",
                "http(s)",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://user:pw@h/x\"",
                "credentials",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nmethod = \"GET\"",
                "method",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nheaders = { Authorization = \"Bearer s\" }",
                "Authorization",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nheaders = { \"X-A\" = \"a\\r\\nX-B: b\" }",
                "line break",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nbearer-token-env = \"not a var\"",
                "environment variable",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\noutput-schema = { type = 12 }",
                "JSON Schema",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nidempotent = true",
                "idempotency-key-header",
            ),
            (
                "[operations.integration-actions.x]\nurl = \"https://h/x\"\nreconcile-url = \"https://h/s/{idempotencyKey}\"",
                "idempotency-key-header",
            ),
            ("[operations]\nwait-event-buffer = 0", "positive"),
            ("[operations]\nsurprise = 1", "unknown field"),
        ] {
            let err = parse(bad).expect_err(bad);
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_command_pins_its_program_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tool.sh");
        std::fs::write(&program, "echo one\n").unwrap();
        let command = RegisteredWorkflowCommand {
            program: program.clone(),
            interpreter: Some(ScriptInterpreter::Sh),
            args: Vec::new(),
            description: None,
            idempotent: false,
            timeout: None,
            input_schema: None,
            output_schema: None,
        };
        let first = command.pin("tool").unwrap();
        assert_eq!(first.digest, bytes_digest(b"echo one\n"));
        assert_eq!(first.interpreter.as_deref(), Some("sh"));
        std::fs::write(&program, "echo two\n").unwrap();
        assert_ne!(command.pin("tool").unwrap().digest, first.digest);
        std::fs::remove_file(&program).unwrap();
        let err = command.pin("tool").unwrap_err();
        assert_eq!(err.error, ContractErrorCode::AssetUnavailable);
    }
}
