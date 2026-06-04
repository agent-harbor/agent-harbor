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
/// the optional `taskExecutor` bundle (engine/mode/iterativePlanning
/// invariants). A failed task-executor validation maps to a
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
            tenant_id: Some("acme".to_string()),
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
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            labels: Default::default(),
            webhooks: vec![],
            fleet: None, // No fleet configuration
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
        };

        assert!(validate_create_task_request(&request).is_ok());
    }

    /// Verifies that CreateTaskRequest validation rejects empty prompt.
    #[test]
    fn test_validate_create_task_request_empty_prompt() {
        let request = CreateTaskRequest {
            tenant_id: Some("acme".to_string()),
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
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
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
            tenant_id: Some("acme".to_string()),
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
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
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
            mode: None,
            iterative_planning: None,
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
            mode: None,
            iterative_planning: None,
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
            mode: None,
            iterative_planning: None,
        };

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: TaskExecutorRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }

    /// Verifies CreateTaskRequest accepts taskExecutor field.
    #[test]
    fn test_create_task_request_with_task_executor() {
        let request = CreateTaskRequest {
            tenant_id: Some("acme".to_string()),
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
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: Some(TaskExecutorRequest::agent_harbor_with_electron()),
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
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

    /// Verifies CreateSessionRequest accepts taskExecutor field.
    #[test]
    fn test_create_session_request_with_task_executor() {
        let request = CreateSessionRequest {
            task_id: None,
            prompt: "Fix the bug".to_string(),
            role: None,
            workspace_path: Some("/tmp/test".to_string()),
            sandbox: None,
            agent: None,
            output: None,
            task_executor: Some(TaskExecutorRequest::native()),
            labels: Default::default(),
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            parent_session_ids: vec![],
            continues_from: None,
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

    // =============================================================================
    // IP-M5 — Iterative-planning property bundle tests
    // =============================================================================

    /// Build a baseline well-formed `CreateTaskRequest` for IP-M5 tests.
    /// Callers mutate the returned value to exercise specific scenarios.
    fn baseline_create_task_request() -> CreateTaskRequest {
        CreateTaskRequest {
            tenant_id: Some("acme".to_string()),
            project_id: Some("storefront".to_string()),
            prompt: "Plan the per-tenant sharding work".to_string(),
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
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            labels: Default::default(),
            webhooks: vec![],
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
        }
    }

    fn well_formed_iterative_planning() -> IterativePlanningOptions {
        let mut sub_agent_prompts = std::collections::HashMap::new();
        sub_agent_prompts.insert(
            "discovery".to_string(),
            "ah-lib/workflows/iterative-planning/discovery.md".to_string(),
        );
        sub_agent_prompts.insert(
            "structuralReview".to_string(),
            "ah-lib/workflows/iterative-planning/structural-review.md".to_string(),
        );
        sub_agent_prompts.insert(
            "technicalReview".to_string(),
            "ah-lib/workflows/iterative-planning/technical-review.md".to_string(),
        );
        IterativePlanningOptions {
            output_path: "specs/Public/Per-Tenant-Sharding.milestones.org".to_string(),
            iteration: IterationMode::String("auto".to_string()),
            max_iterations: Some(5),
            no_final_review: Some(false),
            outer_agent_prompt: "ah-lib/workflows/iterative-planning/outer-agent.md".to_string(),
            sub_agent_prompts,
            related_specs: vec!["specs/Public/Long-Horizon-Task-Execution.md".to_string()],
        }
    }

    /// IP-M5: A well-formed request with `mode = "iterative-planning"` +
    /// `iterativePlanning` passes validation.
    #[test]
    fn test_rest_iterative_planning_payload_validates() {
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: Some(NodejsInterpreterConfig::Auto),
            mode: Some("iterative-planning".to_string()),
            iterative_planning: Some(well_formed_iterative_planning()),
        });

        let result = validate_create_task_request(&request);
        assert!(
            result.is_ok(),
            "expected well-formed iterative-planning request to validate, got {:?}",
            result
        );

        // Roundtrip the camelCase JSON shape documented in the spec.
        let json = serde_json::to_string(&request).expect("serialize");
        assert!(
            json.contains("\"iterativePlanning\""),
            "JSON must use camelCase field name iterativePlanning; got {json}"
        );
        assert!(
            json.contains("\"mode\":\"iterative-planning\""),
            "JSON must include the mode discriminator; got {json}"
        );
        let deserialized: CreateTaskRequest = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(request, deserialized);
    }

    /// IP-M5: `mode = "iterative-planning"` without `iterativePlanning`
    /// returns HTTP 400 with a clear error.
    #[test]
    fn test_rest_iterative_planning_missing_bundle_rejected() {
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: None,
            mode: Some("iterative-planning".to_string()),
            iterative_planning: None,
        });

        let err = validate_create_task_request(&request)
            .expect_err("missing iterativePlanning bundle must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("iterativePlanning"),
            "error message must mention iterativePlanning bundle; got: {message}"
        );
    }

    /// IP-M5: `iterativePlanning.iteration = "0"` returns 400.
    #[test]
    fn test_rest_iteration_zero_rejected() {
        // String "0" is rejected.
        let mut request = baseline_create_task_request();
        let mut bundle = well_formed_iterative_planning();
        bundle.iteration = IterationMode::String("0".to_string());
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: None,
            mode: Some("iterative-planning".to_string()),
            iterative_planning: Some(bundle),
        });
        let err =
            validate_create_task_request(&request).expect_err("iteration = \"0\" must be rejected");
        assert!(
            err.to_string().contains("iteration"),
            "error must mention iteration; got: {err}"
        );

        // Literal integer 0 is also rejected.
        let mut request = baseline_create_task_request();
        let mut bundle = well_formed_iterative_planning();
        bundle.iteration = IterationMode::Count(0);
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: None,
            mode: Some("iterative-planning".to_string()),
            iterative_planning: Some(bundle),
        });
        let err =
            validate_create_task_request(&request).expect_err("iteration = 0 must be rejected");
        assert!(
            err.to_string().contains("iteration"),
            "error must mention iteration; got: {err}"
        );
    }

    /// IP-M5: Pre-existing `taskExecutor.engine = "agent-harbor"` requests
    /// without the new fields validate identically to before the milestone.
    #[test]
    fn test_rest_existing_requests_unchanged() {
        // Case 1: no taskExecutor at all (the most common pre-existing shape).
        let request = baseline_create_task_request();
        assert!(validate_create_task_request(&request).is_ok());

        // Case 2: taskExecutor with engine = agent-harbor but no mode and no bundle.
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest::agent_harbor());
        assert!(
            validate_create_task_request(&request).is_ok(),
            "pre-existing agent-harbor requests without mode must still validate"
        );

        // Case 3: agent-harbor with the Electron interpreter, no mode/bundle.
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest::agent_harbor_with_electron());
        assert!(validate_create_task_request(&request).is_ok());

        // Case 4: explicit JSON that pre-dates IP-M5 — no mode, no iterativePlanning.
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
            },
            "taskExecutor": {
                "engine": "agent-harbor",
                "nodejsInterpreter": "auto"
            }
        }"#;
        let request: CreateTaskRequest = serde_json::from_str(json).expect("parse");
        assert!(
            validate_create_task_request(&request).is_ok(),
            "pre-IP-M5 agent-harbor JSON requests must still validate"
        );
        let executor = request.task_executor.expect("executor present");
        assert!(executor.mode.is_none());
        assert!(executor.iterative_planning.is_none());
    }

    /// IP-M5: setting `mode` with any engine other than `agent-harbor`
    /// is rejected with a validation error.
    #[test]
    fn test_rest_mode_requires_agent_harbor_engine() {
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::Native,
            nodejs_interpreter: None,
            mode: Some("iterative-planning".to_string()),
            iterative_planning: Some(well_formed_iterative_planning()),
        });

        let err = validate_create_task_request(&request)
            .expect_err("mode with engine != agent-harbor must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("agent-harbor"),
            "error must mention engine constraint; got: {message}"
        );
    }

    /// IP-M5: an unknown `mode` value is rejected.
    #[test]
    fn test_rest_unknown_mode_rejected() {
        let mut request = baseline_create_task_request();
        request.task_executor = Some(TaskExecutorRequest {
            engine: TaskExecutorEngineConfig::AgentHarbor,
            nodejs_interpreter: None,
            mode: Some("not-a-real-mode".to_string()),
            iterative_planning: None,
        });
        assert!(validate_create_task_request(&request).is_err());
    }

    /// IP-M5: well-formed integer iteration counts (e.g. `1`, `5`) are accepted.
    #[test]
    fn test_rest_iteration_positive_integer_accepted() {
        for count in [1u32, 3, 5, 10] {
            let mut request = baseline_create_task_request();
            let mut bundle = well_formed_iterative_planning();
            bundle.iteration = IterationMode::Count(count);
            request.task_executor = Some(TaskExecutorRequest {
                engine: TaskExecutorEngineConfig::AgentHarbor,
                nodejs_interpreter: None,
                mode: Some("iterative-planning".to_string()),
                iterative_planning: Some(bundle),
            });
            assert!(
                validate_create_task_request(&request).is_ok(),
                "iteration = {count} should validate"
            );
        }

        // Numeric strings are also accepted.
        for s in ["1", "3", "auto", "AUTO", "Auto"] {
            let mut request = baseline_create_task_request();
            let mut bundle = well_formed_iterative_planning();
            bundle.iteration = IterationMode::String(s.to_string());
            request.task_executor = Some(TaskExecutorRequest {
                engine: TaskExecutorEngineConfig::AgentHarbor,
                nodejs_interpreter: None,
                mode: Some("iterative-planning".to_string()),
                iterative_planning: Some(bundle),
            });
            assert!(
                validate_create_task_request(&request).is_ok(),
                "iteration = {s:?} should validate"
            );
        }
    }

    /// IP-M5: the `iteration` field deserializes from both bare integers
    /// and strings, matching the JSON shape in the spec.
    #[test]
    fn test_iteration_mode_deserialization() {
        let auto: IterationMode = serde_json::from_str("\"auto\"").unwrap();
        assert_eq!(auto, IterationMode::String("auto".to_string()));
        assert!(auto.is_auto());

        let five: IterationMode = serde_json::from_str("5").unwrap();
        assert_eq!(five, IterationMode::Count(5));
        assert_eq!(five.as_count(), Some(5));

        let five_string: IterationMode = serde_json::from_str("\"5\"").unwrap();
        assert_eq!(five_string, IterationMode::String("5".to_string()));
        assert_eq!(five_string.as_count(), Some(5));
    }
}
