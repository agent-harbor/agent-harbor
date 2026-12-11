// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validation helpers for API contract types

use crate::error::ApiContractError;
use crate::types::*;
use ah_domain_types::AgentChoice;
use validator::Validate;

/// Validate a create task request.
///
/// In addition to the structural `validator` checks, this also validates
/// the optional `taskExecutor` bundle (engine + interpreter invariants).
/// A failed task-executor validation maps to a
/// `ApiContractError::Validation` so the REST layer can return HTTP
/// 400 with a problem-details body.
pub fn validate_create_task_request(request: &CreateTaskRequest) -> Result<(), ApiContractError> {
    request.validate()?;
    if let Some(ref executor) = request.task_executor {
        validate_task_executor(executor)?;
    }
    Ok(())
}

/// Validate agent configuration
pub fn validate_agent_config(config: &AgentChoice) -> Result<(), ApiContractError> {
    config.validate()?;
    Ok(())
}

/// Validate runtime configuration
pub fn validate_runtime_config(config: &RuntimeConfig) -> Result<(), ApiContractError> {
    config.validate()?;
    Ok(())
}

/// Validate repository configuration
pub fn validate_repo_config(config: &RepoConfig) -> Result<(), ApiContractError> {
    config.validate()?;

    // Additional validation logic
    match config.mode {
        RepoMode::Git => {
            if config.url.is_none() {
                return Err(ApiContractError::Validation(
                    validator::ValidationErrors::new(),
                ));
            }
        }
        RepoMode::Upload | RepoMode::None => {
            // URL is optional for these modes
        }
    }

    Ok(())
}

/// Validate URL format
pub fn validate_url(url_str: &str) -> Result<(), ApiContractError> {
    url::Url::parse(url_str)?;
    Ok(())
}

/// Validate UUID format
pub fn validate_uuid(uuid_str: &str) -> Result<(), ApiContractError> {
    uuid::Uuid::parse_str(uuid_str)?;
    Ok(())
}

/// Validate ULID format for idempotency keys
pub fn validate_ulid(ulid_str: &str) -> Result<(), ApiContractError> {
    // ULID is 26 characters, base32 encoded
    if ulid_str.len() != 26 {
        return Err(ApiContractError::InvalidUlid(format!(
            "ULID must be 26 characters, got {}",
            ulid_str.len()
        )));
    }
    // Basic check for valid base32 characters (ULIDs use Crockford base32)
    // ULIDs allow 0-9 and A-Z (uppercase)
    for c in ulid_str.chars() {
        if !c.is_ascii_uppercase() && !c.is_ascii_digit() {
            return Err(ApiContractError::InvalidUlid(format!(
                "ULID contains invalid character '{}': {}",
                c, ulid_str
            )));
        }
    }
    Ok(())
}

/// Validate idempotency key
pub fn validate_idempotency_key(key: &IdempotencyKey) -> Result<(), ApiContractError> {
    validate_ulid(&key.0)
}

/// Validate task executor configuration
///
/// Validates the TaskExecutorRequest and returns any warnings or errors.
/// Returns Ok(warnings) on success, or Err with a validation error.
pub fn validate_task_executor(
    executor: &TaskExecutorRequest,
) -> Result<Vec<String>, ApiContractError> {
    executor.validate().map_err(|msg| {
        let mut errors = validator::ValidationErrors::new();
        let mut err = validator::ValidationError::new("invalid_task_executor");
        err.message = Some(msg.into());
        errors.add("taskExecutor", err);
        ApiContractError::Validation(errors)
    })
}

/// Validate task executor configuration if present
///
/// Validates the optional TaskExecutorRequest field in a request.
/// Returns Ok(warnings) if valid or absent, or Err with a validation error.
pub fn validate_optional_task_executor(
    executor: &Option<TaskExecutorRequest>,
) -> Result<Vec<String>, ApiContractError> {
    match executor {
        Some(ref exec) => validate_task_executor(exec),
        None => Ok(vec![]),
    }
}

/// Refuse a [`SubSessionLaunchEnvelope`] the server would have to guess about:
/// an unknown launcher flag, a value that is not one of the documented
/// spellings, or a value that could be read as a flag of its own.
///
/// Every value the envelope carries ends up on a launcher's command line or in
/// its environment on the host that runs the sub-sessions, so the rules are
/// the same wherever an envelope comes from — a create-task request, or the
/// task row the daemon stored it on and reads back at launch time.
pub fn validate_sub_session_launch_envelope(
    envelope: &SubSessionLaunchEnvelope,
) -> Result<(), String> {
    for flag in &envelope.launcher_flags {
        if !SubSessionLaunchEnvelope::ACCEPTED_LAUNCHER_FLAGS.contains(&flag.as_str()) {
            return Err(format!(
                "subSessionLaunch.launcherFlags accepts only {:?}, not {flag:?}",
                SubSessionLaunchEnvelope::ACCEPTED_LAUNCHER_FLAGS
            ));
        }
    }
    if let Some(home) = envelope.home_isolation.as_deref() {
        if home != "isolated" && home != "host" {
            return Err(format!(
                "subSessionLaunch.homeIsolation must be `isolated` or `host`, not {home:?}"
            ));
        }
    }
    if let Some(kind) = envelope.sandbox_type.as_deref() {
        if !SubSessionLaunchEnvelope::ACCEPTED_SANDBOX_TYPES.contains(&kind) {
            return Err(format!(
                "subSessionLaunch.sandboxType must be one of {:?}, not {kind:?}",
                SubSessionLaunchEnvelope::ACCEPTED_SANDBOX_TYPES
            ));
        }
    }
    let values = [
        ("vmOrchestrator", envelope.vm_orchestrator.as_deref()),
        ("vmGuestOs", envelope.vm_guest_os.as_deref()),
        ("vmName", envelope.vm_name.as_deref()),
        ("startingPoint", envelope.starting_point.as_deref()),
        ("account", envelope.account.as_deref()),
    ];
    for (name, value) in values {
        if let Some(value) = value {
            validate_launch_value(name, value)?;
        }
    }
    if let Some(supervisor) = &envelope.supervisor {
        validate_supervisor_session_id(&supervisor.session_id)?;
        if let Some(database) = supervisor.database.as_deref() {
            validate_supervisor_database(database)?;
        }
    }
    for (slot, assignment) in &envelope.slots {
        validate_launch_value("slots", slot)?;
        if let Some(account) = assignment.account.as_deref() {
            validate_launch_value("slots.account", account)?;
        }
        if let Some(hint) = assignment.account_hint.as_deref() {
            validate_launch_value("slots.accountHint", hint)?;
        }
        for file in &assignment.collect_output_files {
            validate_collect_output_file(slot, file)?;
        }
    }
    Ok(())
}

/// A plain launcher-flag VALUE: non-blank, not readable as a flag of its own,
/// no control characters.
pub fn validate_launch_value(name: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.starts_with('-') || value.chars().any(char::is_control) {
        return Err(format!(
            "subSessionLaunch.{name} must be a plain value, not {value:?}"
        ));
    }
    Ok(())
}

/// `subSessionLaunch.supervisor.sessionId` — handed to a launcher as
/// `AH_NOTIFY_SESSION_ID` (and its alias `AH_SUPERVISOR_SESSION_ID`), so a
/// session id's own charset and nothing else.
pub fn validate_supervisor_session_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 200
        || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "subSessionLaunch.supervisor.sessionId must be a session id, not {id:?}"
        ));
    }
    Ok(())
}

/// `subSessionLaunch.supervisor.database` — handed to a launcher as
/// `AH_SUPERVISOR_DAEMON_DB_PATH`: an absolute path with no control characters.
pub fn validate_supervisor_database(database: &str) -> Result<(), String> {
    if !std::path::Path::new(database).is_absolute() || database.chars().any(char::is_control) {
        return Err(format!(
            "subSessionLaunch.supervisor.database must be an absolute path, not {database:?}"
        ));
    }
    Ok(())
}

/// One `--collect-output-file` of a slot: a relative path inside the
/// workspace that cannot be read as a flag and carries no control characters.
pub fn validate_collect_output_file(slot: &str, file: &str) -> Result<(), String> {
    if file.trim().is_empty()
        || file.starts_with('-')
        || file.chars().any(char::is_control)
        || std::path::Path::new(file).is_absolute()
        || file.starts_with('\\')
        || file.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(format!(
            "subSessionLaunch.slots.{slot}.collectOutputFiles must be relative paths inside the \
             workspace, not {file:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProblemDetails;
    use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
    use serde_json;

    /// Verifies that CreateTaskRequest validation passes with valid fields.
    #[test]
    fn test_validate_create_task_request_valid() {
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: Some("acme".to_string()),
            project_id: Some("storefront".to_string()),
            prompt: "Fix the bug".to_string(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some("https://github.com/acme/storefront.git".parse().unwrap()),
                branch: Some("main".to_string()),
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Devcontainer,
                devcontainer_path: Some(".devcontainer/devcontainer.json".to_string()),
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: Default::default(),
            webhooks: vec![],
            fleet: None, // No fleet configuration
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        assert!(validate_create_task_request(&request).is_ok());
    }

    /// Verifies that CreateTaskRequest validation rejects empty prompt.
    #[test]
    fn test_validate_create_task_request_empty_prompt() {
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: Some("acme".to_string()),
            project_id: Some("storefront".to_string()),
            prompt: "".to_string(), // Invalid: empty prompt
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some("https://github.com/acme/storefront.git".parse().unwrap()),
                branch: Some("main".to_string()),
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Devcontainer,
                devcontainer_path: Some(".devcontainer/devcontainer.json".to_string()),
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        assert!(validate_create_task_request(&request).is_err());
    }

    /// Verifies that RepoConfig validation requires URL for Git mode.
    #[test]
    fn test_validate_repo_config_git_without_url() {
        let config = RepoConfig {
            mode: RepoMode::Git,
            url: None, // Invalid: Git mode requires URL
            branch: Some("main".to_string()),
            commit: None,
        };

        assert!(validate_repo_config(&config).is_err());
    }

    /// Verifies that validate_ulid accepts valid 26-character ULIDs.
    #[test]
    fn test_validate_ulid_valid() {
        let valid_ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let result = validate_ulid(valid_ulid);
        assert!(result.is_ok());
    }

    /// Verifies that validate_ulid rejects ULIDs with wrong length.
    #[test]
    fn test_validate_ulid_invalid_length() {
        let invalid_ulid = "01HVZ6K9T1N8S6M3V3Q3F0X5B78"; // 27 chars
        assert!(validate_ulid(invalid_ulid).is_err());
    }

    /// Verifies that validate_ulid rejects ULIDs with invalid characters.
    #[test]
    fn test_validate_ulid_invalid_chars() {
        let invalid_ulid = "01HVZ6K9T1N8S6M3V3Q3F0X5@"; // Contains @
        assert!(validate_ulid(invalid_ulid).is_err());
    }

    /// Verifies that IdempotencyKey validation accepts valid ULID keys.
    #[test]
    fn test_validate_idempotency_key_valid() {
        let key = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
        assert!(validate_idempotency_key(&key).is_ok());
    }

    /// Verifies that IdempotencyKey validation rejects non-ULID keys.
    #[test]
    fn test_validate_idempotency_key_invalid() {
        let key = IdempotencyKey("invalid-key".to_string());
        assert!(validate_idempotency_key(&key).is_err());
    }

    /// Verifies that CreateTaskRequest serializes and deserializes correctly.
    #[test]
    fn test_serialization_roundtrip_create_task_request() {
        let original = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: Some("acme".to_string()),
            project_id: Some("storefront".to_string()),
            prompt: "Fix the bug".to_string(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some("https://github.com/acme/storefront.git".parse().unwrap()),
                branch: Some("main".to_string()),
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Devcontainer,
                devcontainer_path: Some(".devcontainer/devcontainer.json".to_string()),
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: CreateTaskRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }

    /// Verifies that SessionEvent serializes and deserializes correctly.
    #[test]
    fn test_serialization_roundtrip_session_event() {
        let original = SessionEvent::thought(
            "Analyzing the code".to_string(),
            Some("Need to understand the structure".to_string()),
            chrono::Utc::now().timestamp() as u64,
        );

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: SessionEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }

    /// Verifies that ProblemDetails serializes and deserializes correctly.
    #[test]
    fn test_problem_details_serialization() {
        let problem = ProblemDetails {
            problem_type: "https://docs.example.com/errors/validation".to_string(),
            title: "Invalid request".to_string(),
            status: Some(400),
            detail: "repo.url must be provided when repo.mode=git".to_string(),
            errors: std::collections::HashMap::from([(
                "repo.url".to_string(),
                vec!["is required".to_string()],
            )]),
        };

        let json = serde_json::to_string(&problem).unwrap();
        let deserialized: ProblemDetails = serde_json::from_str(&json).unwrap();
        assert_eq!(problem, deserialized);
    }

    /// Verifies that PaginationQuery handles empty and populated values.
    #[test]
    fn test_pagination_query_edge_cases() {
        // Test empty pagination (should use defaults)
        let query = PaginationQuery {
            page: None,
            per_page: None,
        };
        let json = serde_json::to_string(&query).unwrap();
        let deserialized: PaginationQuery = serde_json::from_str(&json).unwrap();
        assert_eq!(query, deserialized);

        // Test with values
        let query_with_values = PaginationQuery {
            page: Some(2),
            per_page: Some(50),
        };
        let json = serde_json::to_string(&query_with_values).unwrap();
        let deserialized: PaginationQuery = serde_json::from_str(&json).unwrap();
        assert_eq!(query_with_values, deserialized);
    }

    // =============================================================================
    // Task Executor Tests
    // =============================================================================

    /// Verifies TaskExecutorRequest default is native engine.
    #[test]
    fn test_task_executor_request_default() {
        let executor = TaskExecutorRequest::default();
        assert_eq!(executor.engine, TaskExecutorEngineConfig::Native);
        assert!(executor.nodejs_interpreter.is_none());
        assert!(!executor.uses_loop_driver());
    }

    /// Verifies TaskExecutorRequest::native() creates a native executor.
    #[test]
    fn test_task_executor_request_native() {
        let executor = TaskExecutorRequest::native();
        assert_eq!(executor.engine, TaskExecutorEngineConfig::Native);
        assert!(executor.nodejs_interpreter.is_none());
        assert!(!executor.uses_loop_driver());
    }

    /// Verifies TaskExecutorRequest::agent_harbor() creates an agent-harbor executor.
    #[test]
    fn test_task_executor_request_agent_harbor() {
        let executor = TaskExecutorRequest::agent_harbor();
        assert_eq!(executor.engine, TaskExecutorEngineConfig::AgentHarbor);
        assert_eq!(
            executor.nodejs_interpreter,
            Some(NodejsInterpreterConfig::Auto)
        );
        assert!(executor.uses_loop_driver());
    }

    /// Verifies TaskExecutorRequest::agent_harbor_with_electron() creates an agent-harbor executor with Electron.
    #[test]
    fn test_task_executor_request_agent_harbor_with_electron() {
        let executor = TaskExecutorRequest::agent_harbor_with_electron();
        assert_eq!(executor.engine, TaskExecutorEngineConfig::AgentHarbor);
        assert_eq!(
            executor.nodejs_interpreter,
            Some(NodejsInterpreterConfig::Electron)
        );
        assert!(executor.uses_loop_driver());
    }

    /// Verifies TaskExecutorRequest validation succeeds for valid configuration.
    #[test]
    fn test_task_executor_request_validation_valid() {
        let executor = TaskExecutorRequest::agent_harbor();
        let result = validate_task_executor(&executor);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty()); // No warnings
    }

    /// Verifies TaskExecutorRequest validation warns when nodejs_interpreter is set with native engine.
    #[test]
    fn test_task_executor_request_validation_warns_on_ignored_interpreter() {
        let executor = TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::Native,
            nodejs_interpreter: Some(NodejsInterpreterConfig::Electron),
        };
        let result = validate_task_executor(&executor);
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("ignored"));
    }

    /// Verifies TaskExecutorRequest validation rejects empty path.
    #[test]
    fn test_task_executor_request_validation_rejects_empty_path() {
        let executor = TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: Some(NodejsInterpreterConfig::Path("".to_string())),
        };
        let result = validate_task_executor(&executor);
        assert!(result.is_err());
    }

    /// Verifies validate_optional_task_executor returns Ok for None.
    #[test]
    fn test_validate_optional_task_executor_none() {
        let result = validate_optional_task_executor(&None);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    /// Verifies validate_optional_task_executor validates Some values.
    #[test]
    fn test_validate_optional_task_executor_some() {
        let executor = Some(TaskExecutorRequest::agent_harbor());
        let result = validate_optional_task_executor(&executor);
        assert!(result.is_ok());
    }

    /// Verifies TaskExecutorEngineConfig serializes to kebab-case.
    #[test]
    fn test_task_executor_engine_config_serialization() {
        // Native
        let native = TaskExecutorEngineConfig::Native;
        let json = serde_json::to_string(&native).unwrap();
        assert_eq!(json, "\"native\"");

        // AgentHarbor
        let agent_harbor = TaskExecutorEngineConfig::AgentHarbor;
        let json = serde_json::to_string(&agent_harbor).unwrap();
        assert_eq!(json, "\"agent-harbor\"");
    }

    /// Verifies TaskExecutorEngineConfig deserializes from kebab-case and aliases.
    #[test]
    fn test_task_executor_engine_config_deserialization() {
        // Native
        let native: TaskExecutorEngineConfig = serde_json::from_str("\"native\"").unwrap();
        assert_eq!(native, TaskExecutorEngineConfig::Native);

        // AgentHarbor
        let agent_harbor: TaskExecutorEngineConfig =
            serde_json::from_str("\"agent-harbor\"").unwrap();
        assert_eq!(agent_harbor, TaskExecutorEngineConfig::AgentHarbor);

        // AgentHarbor alias "ah"
        let ah: TaskExecutorEngineConfig = serde_json::from_str("\"ah\"").unwrap();
        assert_eq!(ah, TaskExecutorEngineConfig::AgentHarbor);
    }

    /// Verifies NodejsInterpreterConfig serializes correctly.
    #[test]
    fn test_nodejs_interpreter_config_serialization() {
        // Auto
        let auto = NodejsInterpreterConfig::Auto;
        let json = serde_json::to_string(&auto).unwrap();
        assert_eq!(json, "\"auto\"");

        // Electron
        let electron = NodejsInterpreterConfig::Electron;
        let json = serde_json::to_string(&electron).unwrap();
        assert_eq!(json, "\"electron\"");

        // Path
        let path = NodejsInterpreterConfig::Path("/usr/bin/node".to_string());
        let json = serde_json::to_string(&path).unwrap();
        assert_eq!(json, "\"/usr/bin/node\"");
    }

    /// Verifies NodejsInterpreterConfig deserializes correctly.
    #[test]
    fn test_nodejs_interpreter_config_deserialization() {
        // Auto
        let auto: NodejsInterpreterConfig = serde_json::from_str("\"auto\"").unwrap();
        assert_eq!(auto, NodejsInterpreterConfig::Auto);

        // Electron
        let electron: NodejsInterpreterConfig = serde_json::from_str("\"electron\"").unwrap();
        assert_eq!(electron, NodejsInterpreterConfig::Electron);

        // Path (untagged, so any string that's not auto/electron becomes a path)
        let path: NodejsInterpreterConfig =
            serde_json::from_str("\"/usr/local/bin/node\"").unwrap();
        assert_eq!(
            path,
            NodejsInterpreterConfig::Path("/usr/local/bin/node".to_string())
        );
    }

    /// Verifies TaskExecutorRequest full JSON serialization roundtrip.
    #[test]
    fn test_task_executor_request_serialization_roundtrip() {
        let original = TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: Some(NodejsInterpreterConfig::Path(
                "/opt/node/bin/node".to_string(),
            )),
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: TaskExecutorRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }

    /// Verifies CreateTaskRequest accepts taskExecutor field.
    #[test]
    fn test_create_task_request_with_task_executor() {
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: Some("acme".to_string()),
            project_id: Some("storefront".to_string()),
            prompt: "Fix the bug".to_string(),
            repo: RepoConfig {
                mode: RepoMode::Git,
                url: Some("https://github.com/acme/storefront.git".parse().unwrap()),
                branch: Some("main".to_string()),
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Devcontainer,
                devcontainer_path: Some(".devcontainer/devcontainer.json".to_string()),
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: Some(TaskExecutorRequest::agent_harbor_with_electron()),
            extensions: None,
            manager: None,
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        assert!(validate_create_task_request(&request).is_ok());

        // Verify serialization includes taskExecutor
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"taskExecutor\""));
        assert!(json.contains("\"engine\":\"agent-harbor\""));
        assert!(json.contains("\"nodejsInterpreter\":\"electron\""));

        // Verify roundtrip
        let deserialized: CreateTaskRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(request, deserialized);
    }

    /// Verifies CreateTaskRequest defaults taskExecutor to None (native behavior).
    #[test]
    fn test_create_task_request_default_task_executor() {
        let json = r#"{
            "prompt": "Fix the bug",
            "repo": {
                "mode": "git",
                "url": "https://github.com/acme/storefront.git",
                "branch": "main"
            },
            "runtime": {
                "type": "local"
            },
            "agents": [{
                "agent": {
                    "software": "Claude",
                    "version": "latest"
                },
                "model": "sonnet",
                "count": 1,
                "settings": {}
            }],
            "output": {
                "format": "text",
                "flavor": "native",
                "nonInteractive": false
            }
        }"#;

        let request: CreateTaskRequest = serde_json::from_str(json).unwrap();
        assert!(request.task_executor.is_none()); // Defaults to None
    }

    /// Verifies CreateTaskRequest carries the per-task `extensions` field (the REST
    /// surface of `--with` / `--without`), parses it, and round-trips it with
    /// camelCase keys; and that omitting it defaults to None (falls through to
    /// the layered defaults).
    #[test]
    fn test_rest_extensions_request_field() {
        use crate::types::ExtensionsRequest;

        let json = serde_json::json!({
            "prompt": "do the thing",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "agent": { "software": "Claude", "version": "latest" },
                "model": "sonnet",
                "count": 1,
                "settings": {}
            }],
            "output": { "format": "text", "flavor": "native", "nonInteractive": false },
            "extensions": {
                "with": ["figma-wireframing", "spec-review@1.2.0"],
                "without": ["stale-extra"]
            }
        });

        let request: CreateTaskRequest = serde_json::from_value(json).unwrap();
        let extensions = request.extensions.as_ref().expect("extensions block parsed");
        // Bare-name `with` entries parse into structured selectors (name +
        // optional version), and an `@version` suffix splits into `version`.
        assert_eq!(
            extensions.with.iter().map(|e| e.reference()).collect::<Vec<_>>(),
            vec![
                "figma-wireframing".to_string(),
                "spec-review@1.2.0".to_string()
            ]
        );
        assert_eq!(extensions.with[1].name, "spec-review");
        assert_eq!(extensions.with[1].version.as_deref(), Some("1.2.0"));
        assert_eq!(extensions.without, vec!["stale-extra".to_string()]);

        // Round-trips through JSON; the field name is `extensions`. Bare-name
        // selectors keep their compact string wire form.
        let reserialized = serde_json::to_value(&request).unwrap();
        assert!(reserialized.get("extensions").is_some());
        assert_eq!(reserialized["extensions"]["with"][0], "figma-wireframing");
        assert_eq!(reserialized["extensions"]["with"][1], "spec-review@1.2.0");
        assert_eq!(reserialized["extensions"]["without"][0], "stale-extra");

        // Omitting `extensions` defaults to None (falls through to layered defaults).
        let without_json = serde_json::json!({
            "prompt": "no extensions override",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "agents": [{
                "agent": { "software": "Claude", "version": "latest" },
                "model": "sonnet",
                "count": 1,
                "settings": {}
            }],
            "output": { "format": "text", "flavor": "native", "nonInteractive": false }
        });
        let no_extensions: CreateTaskRequest = serde_json::from_value(without_json).unwrap();
        assert!(no_extensions.extensions.is_none());

        // A default ExtensionsRequest serializes to an empty object (both lists skip
        // when empty), matching the manager.autoAnswer defaulting shape.
        let empty = serde_json::to_value(ExtensionsRequest::default()).unwrap();
        assert_eq!(empty, serde_json::json!({}));
    }

    /// Verifies CreateSessionRequest accepts taskExecutor field.
    #[test]
    fn test_create_session_request_with_task_executor() {
        let request = CreateSessionRequest {
            task_id: None,
            prompt: "Fix the bug".to_string(),
            role: None,
            workspace_path: Some("/tmp/test".to_string()),
            sandbox: None,
            secret_shielding: None,
            agent: None,
            output: None,
            task_executor: Some(TaskExecutorRequest::native()),
            labels: Default::default(),
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            parent_session_ids: vec![],
            continues_from: None,
            name: None,
            replace: false,
            manager: None,
            origin_front_end: None,
            completion_criteria: None,
        };

        // Verify serialization includes taskExecutor
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"taskExecutor\""));

        // Verify roundtrip
        let deserialized: CreateSessionRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(request, deserialized);
    }

    /// Verifies TaskExecutorEngineConfig Display and FromStr work correctly.
    #[test]
    fn test_task_executor_engine_config_display_and_from_str() {
        use std::str::FromStr;

        // Native
        assert_eq!(TaskExecutorEngineConfig::Native.to_string(), "native");
        assert_eq!(
            TaskExecutorEngineConfig::from_str("native").unwrap(),
            TaskExecutorEngineConfig::Native
        );

        // AgentHarbor
        assert_eq!(
            TaskExecutorEngineConfig::AgentHarbor.to_string(),
            "agent-harbor"
        );
        assert_eq!(
            TaskExecutorEngineConfig::from_str("agent-harbor").unwrap(),
            TaskExecutorEngineConfig::AgentHarbor
        );
        assert_eq!(
            TaskExecutorEngineConfig::from_str("ah").unwrap(),
            TaskExecutorEngineConfig::AgentHarbor
        );

        // Invalid
        assert!(TaskExecutorEngineConfig::from_str("invalid").is_err());
    }

    /// Verifies NodejsInterpreterConfig Display and FromStr work correctly.
    #[test]
    fn test_nodejs_interpreter_config_display_and_from_str() {
        use std::str::FromStr;

        // Auto
        assert_eq!(NodejsInterpreterConfig::Auto.to_string(), "auto");
        assert_eq!(
            NodejsInterpreterConfig::from_str("auto").unwrap(),
            NodejsInterpreterConfig::Auto
        );

        // Electron
        assert_eq!(NodejsInterpreterConfig::Electron.to_string(), "electron");
        assert_eq!(
            NodejsInterpreterConfig::from_str("electron").unwrap(),
            NodejsInterpreterConfig::Electron
        );

        // Path
        let path = NodejsInterpreterConfig::Path("/usr/bin/node".to_string());
        assert_eq!(path.to_string(), "/usr/bin/node");
        assert_eq!(
            NodejsInterpreterConfig::from_str("/usr/bin/node").unwrap(),
            path
        );
    }

    /// Verifies that a session-creation request accepts and validates the
    /// `secretShielding { mode, secrets[], patterns }` block, that the block
    /// round-trips with kebab-case field names, and that the secret values it
    /// carries are never echoed back in the session-creation response.
    #[test]
    fn test_rest_secret_shielding_request_field() {
        use crate::types::{CreateSessionResponse, SecretShieldMode};

        // A session-creation request carrying the secretShielding block exactly
        // as documented in REST-Service/API.md.
        let json = serde_json::json!({
            "prompt": "do the thing",
            "secretShielding": {
                "mode": "strict",
                "patterns": true,
                "secrets": [
                    {
                        "from-files": [".env", "**/*.pem"],
                        "from-env": ["DATABASE_URL"],
                        "values": ["super-secret-literal-value"],
                        "min-length": 8
                    }
                ]
            }
        });

        let request: CreateSessionRequest = serde_json::from_value(json).unwrap();
        let shielding = request.secret_shielding.as_ref().expect("secretShielding block parsed");
        assert_eq!(shielding.effective_mode(), SecretShieldMode::Strict);
        assert!(shielding.effective_patterns());
        assert_eq!(shielding.secrets.len(), 1);
        assert_eq!(
            shielding.secrets[0].from_files,
            vec![".env".to_string(), "**/*.pem".to_string()]
        );
        assert_eq!(
            shielding.secrets[0].from_env,
            vec!["DATABASE_URL".to_string()]
        );
        assert_eq!(shielding.secrets[0].min_length, Some(8));

        // The request validates successfully with the shielding block present.
        assert!(request.validate().is_ok());

        // The block round-trips through JSON using kebab-case keys (the request
        // field itself uses the camelCase wire name `secretShielding`).
        let reserialized = serde_json::to_value(&request).unwrap();
        assert!(reserialized.get("secretShielding").is_some());
        let block = &reserialized["secretShielding"];
        assert!(block["secrets"][0].get("from-files").is_some());
        assert!(block["secrets"][0].get("min-length").is_some());

        // The session-creation response carries no field that could echo a
        // resolved secret value back to the caller: values are resolved on the
        // executor only.
        let response = CreateSessionResponse {
            session_id: "sess-1".to_string(),
            task_id: None,
            status: SessionStatus::Provisioning,
            links: SessionLinks {
                self_link: "/api/v1/sessions/sess-1".to_string(),
                events: "/api/v1/sessions/sess-1/events".to_string(),
                logs: "/api/v1/sessions/sess-1/logs".to_string(),
            },
        };
        let response_json = serde_json::to_string(&response).unwrap();
        assert!(!response_json.contains("secretShielding"));
        assert!(!response_json.contains("super-secret-literal-value"));
        assert!(!response_json.contains("DATABASE_URL"));
    }

    /// The envelope gaps a launcher would otherwise have had to guess about:
    /// a `collectOutputFiles` entry readable as a flag or carrying a control
    /// character, and a `sandboxType` no launcher documents. The legitimate
    /// spellings stay accepted.
    #[test]
    fn a_launch_envelope_refuses_flag_shaped_output_files_and_unknown_sandbox_types() {
        let refused = [
            serde_json::json!({ "slots": { "a": { "collectOutputFiles": ["-o/etc/x"] } } }),
            serde_json::json!({ "slots": { "a": { "collectOutputFiles": ["--prompt-file=x"] } } }),
            serde_json::json!({ "slots": { "a": { "collectOutputFiles": ["out\nfile"] } } }),
            serde_json::json!({ "slots": { "a": { "collectOutputFiles": ["out\u{0}.json"] } } }),
            serde_json::json!({ "slots": { "a": { "collectOutputFiles": ["\\server\\x"] } } }),
            serde_json::json!({ "sandbox": true, "sandboxType": "none" }),
            serde_json::json!({ "sandbox": true, "sandboxType": "--no-sandbox" }),
            serde_json::json!({ "sandbox": true, "sandboxType": "Local" }),
            serde_json::json!({ "supervisor": { "sessionId": "s", "database": "/db\n.sqlite" } }),
        ];
        for value in refused {
            let envelope: SubSessionLaunchEnvelope =
                serde_json::from_value(value.clone()).expect("well-formed JSON");
            assert!(
                validate_sub_session_launch_envelope(&envelope).is_err(),
                "{value} must be refused"
            );
        }
        for kind in SubSessionLaunchEnvelope::ACCEPTED_SANDBOX_TYPES {
            let envelope: SubSessionLaunchEnvelope = serde_json::from_value(serde_json::json!({
                "sandbox": true,
                "sandboxType": kind,
                "slots": { "a": { "collectOutputFiles": ["target/ah-review/run/out.json"] } }
            }))
            .expect("well-formed JSON");
            assert_eq!(validate_sub_session_launch_envelope(&envelope), Ok(()));
        }
    }
}
