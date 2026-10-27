// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant validation helpers for executor binding and task assignment.
//!
//! This module provides functions to validate tenant isolation at the executor
//! level, ensuring that:
//!
//! 1. Executors can only run tasks from their bound tenant
//! 2. Fleet members belong to the same tenant
//! 3. Cross-tenant access attempts are rejected with clear errors
//!
//! # Security Model
//!
//! Tenant binding is established during executor enrollment and is immutable.
//! The binding is cryptographically authenticated via JWT claims in the
//! enrollment token. All validation functions in this module enforce the
//! invariant that tenant boundaries are never crossed.
//!
//! # Usage
//!
//! ```ignore
//! use ah_rest_server::middleware::tenant_validation::{
//!     validate_task_executor_tenant,
//!     validate_fleet_homogeneity,
//!     TenantValidationError,
//! };
//!
//! // Before assigning a task to an executor:
//! validate_task_executor_tenant(&task_tenant_id, &executor_tenant_id)?;
//!
//! // Before adding an executor to a fleet:
//! validate_fleet_homogeneity(&fleet_tenant_id, &executor_tenant_id)?;
//! ```

use thiserror::Error;

/// Errors that can occur during tenant validation.
#[derive(Debug, Clone, Error)]
pub enum TenantValidationError {
    /// Task tenant does not match executor tenant.
    #[error(
        "Tenant mismatch: task belongs to tenant '{task_tenant}' but executor is bound to tenant '{executor_tenant}'"
    )]
    TaskExecutorMismatch {
        task_tenant: String,
        executor_tenant: String,
    },

    /// Fleet tenant does not match executor tenant.
    #[error(
        "Fleet homogeneity violation: executor belongs to tenant '{executor_tenant}' but fleet is bound to tenant '{fleet_tenant}'"
    )]
    FleetHomogeneityViolation {
        executor_tenant: String,
        fleet_tenant: String,
    },

    /// Executor is not bound to any tenant.
    #[error("Executor '{executor_id}' is not bound to any tenant")]
    ExecutorUnbound { executor_id: String },

    /// Task is not associated with a tenant.
    #[error("Task '{task_id}' is not associated with any tenant")]
    TaskUnbound { task_id: String },
}

/// Validate that a task can be assigned to an executor.
///
/// This function enforces the invariant that tasks can only run on executors
/// that belong to the same tenant. It is called before task assignment to
/// prevent cross-tenant execution.
///
/// # Arguments
///
/// * `task_tenant_id` - The tenant ID of the task being assigned
/// * `executor_tenant_id` - The tenant ID the executor is bound to
///
/// # Returns
///
/// * `Ok(())` if the tenants match
/// * `Err(TenantValidationError::TaskExecutorMismatch)` if they don't match
///
/// # Security
///
/// This is a critical security check. Bypassing it would allow cross-tenant
/// code execution, which is a severe security violation.
pub fn validate_task_executor_tenant(
    task_tenant_id: &str,
    executor_tenant_id: &str,
) -> Result<(), TenantValidationError> {
    if task_tenant_id != executor_tenant_id {
        return Err(TenantValidationError::TaskExecutorMismatch {
            task_tenant: task_tenant_id.to_string(),
            executor_tenant: executor_tenant_id.to_string(),
        });
    }
    Ok(())
}

/// Validate that an executor can be added to a fleet.
///
/// This function enforces fleet homogeneity - all executors in a fleet must
/// belong to the same tenant. This is validated during executor enrollment
/// and fleet assignment.
///
/// # Arguments
///
/// * `fleet_tenant_id` - The tenant ID the fleet is bound to
/// * `executor_tenant_id` - The tenant ID the executor is bound to
///
/// # Returns
///
/// * `Ok(())` if the tenants match
/// * `Err(TenantValidationError::FleetHomogeneityViolation)` if they don't match
///
/// # Security
///
/// Fleet homogeneity ensures that workloads distributed across a fleet cannot
/// accidentally or maliciously cross tenant boundaries.
pub fn validate_fleet_homogeneity(
    fleet_tenant_id: &str,
    executor_tenant_id: &str,
) -> Result<(), TenantValidationError> {
    if fleet_tenant_id != executor_tenant_id {
        return Err(TenantValidationError::FleetHomogeneityViolation {
            executor_tenant: executor_tenant_id.to_string(),
            fleet_tenant: fleet_tenant_id.to_string(),
        });
    }
    Ok(())
}

/// Validate that an executor has a tenant binding.
///
/// # Arguments
///
/// * `executor_id` - Identifier of the executor
/// * `executor_tenant_id` - Optional tenant ID (None if not bound)
///
/// # Returns
///
/// * `Ok(&str)` with a reference to the tenant ID if bound
/// * `Err(TenantValidationError::ExecutorUnbound)` if not bound
pub fn require_executor_tenant<'a>(
    executor_id: &str,
    executor_tenant_id: Option<&'a str>,
) -> Result<&'a str, TenantValidationError> {
    executor_tenant_id.ok_or_else(|| TenantValidationError::ExecutorUnbound {
        executor_id: executor_id.to_string(),
    })
}

/// Validate that a task has a tenant association.
///
/// # Arguments
///
/// * `task_id` - Identifier of the task
/// * `task_tenant_id` - Optional tenant ID (None if not associated)
///
/// # Returns
///
/// * `Ok(&str)` with a reference to the tenant ID if associated
/// * `Err(TenantValidationError::TaskUnbound)` if not associated
pub fn require_task_tenant<'a>(
    task_id: &str,
    task_tenant_id: Option<&'a str>,
) -> Result<&'a str, TenantValidationError> {
    task_tenant_id.ok_or_else(|| TenantValidationError::TaskUnbound {
        task_id: task_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==========================================================================
    // Unit Tests for Task-Executor Tenant Validation
    // ==========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_task_executor_tenant_match_succeeds() {
        let org_id = "123e4567-e89b-12d3-a456-426614174000";
        let result = validate_task_executor_tenant(org_id, org_id);
        assert!(result.is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_task_executor_tenant_mismatch_fails() {
        let task_tenant = "123e4567-e89b-12d3-a456-426614174000";
        let executor_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

        let result = validate_task_executor_tenant(task_tenant, executor_tenant);
        assert!(result.is_err());

        match result {
            Err(TenantValidationError::TaskExecutorMismatch {
                task_tenant: t,
                executor_tenant: e,
            }) => {
                assert_eq!(t, task_tenant);
                assert_eq!(e, executor_tenant);
            }
            _ => panic!("Expected TaskExecutorMismatch error"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_task_executor_default_tenant_match() {
        let default_tenant = "00000000-0000-0000-0000-000000000000";
        let result = validate_task_executor_tenant(default_tenant, default_tenant);
        assert!(result.is_ok());
    }

    // ==========================================================================
    // Unit Tests for Fleet Homogeneity Validation
    // ==========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_fleet_homogeneity_match_succeeds() {
        let org_id = "123e4567-e89b-12d3-a456-426614174000";
        let result = validate_fleet_homogeneity(org_id, org_id);
        assert!(result.is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fleet_homogeneity_violation_fails() {
        let fleet_tenant = "123e4567-e89b-12d3-a456-426614174000";
        let executor_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

        let result = validate_fleet_homogeneity(fleet_tenant, executor_tenant);
        assert!(result.is_err());

        match result {
            Err(TenantValidationError::FleetHomogeneityViolation {
                executor_tenant: e,
                fleet_tenant: f,
            }) => {
                assert_eq!(e, executor_tenant);
                assert_eq!(f, fleet_tenant);
            }
            _ => panic!("Expected FleetHomogeneityViolation error"),
        }
    }

    // ==========================================================================
    // Unit Tests for Tenant Requirement Validation
    // ==========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_require_executor_tenant_present() {
        let org_id = "123e4567-e89b-12d3-a456-426614174000";
        let result = require_executor_tenant("executor-1", Some(org_id));
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), org_id);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_require_executor_tenant_missing() {
        let result = require_executor_tenant("executor-1", None);
        assert!(result.is_err());

        match result {
            Err(TenantValidationError::ExecutorUnbound { executor_id }) => {
                assert_eq!(executor_id, "executor-1");
            }
            _ => panic!("Expected ExecutorUnbound error"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_require_task_tenant_present() {
        let org_id = "123e4567-e89b-12d3-a456-426614174000";
        let result = require_task_tenant("task-1", Some(org_id));
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), org_id);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_require_task_tenant_missing() {
        let result = require_task_tenant("task-1", None);
        assert!(result.is_err());

        match result {
            Err(TenantValidationError::TaskUnbound { task_id }) => {
                assert_eq!(task_id, "task-1");
            }
            _ => panic!("Expected TaskUnbound error"),
        }
    }
}
