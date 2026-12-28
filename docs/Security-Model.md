# Multi-Tenant Access Point Security Model

## Overview

This document describes the security model for the Agent Harbor multi-tenant access point. It covers authentication, authorization, tenant isolation, and security controls implemented to protect against common attack vectors.

**Status**: Implementation complete as of M7 (Security Audit and Hardening)

**Related Specifications**:

- `specs/Multi-Tenant-Access-Point.status.org` (M1-M7)
- `specs/Proposed-Database-Schema.md` (Multi-tenancy design)

## Table of Contents

1. [Threat Model](#threat-model)
2. [Security Architecture](#security-architecture)
3. [Authentication](#authentication)
4. [Authorization and Tenant Isolation](#authorization-and-tenant-isolation)
5. [Rate Limiting](#rate-limiting)
6. [Audit Logging](#audit-logging)
7. [Input Validation](#input-validation)
8. [Security Controls Summary](#security-controls-summary)
9. [Deployment Modes](#deployment-modes)
10. [Security Testing](#security-testing)
11. [Incident Response](#incident-response)

---

## Threat Model

### Assets

1. **Tenant Data**: Tasks, sessions, agents, repositories, and audit logs
2. **Authentication Credentials**: JWT secrets, API keys
3. **Code Execution Capabilities**: Agent sessions executing arbitrary code
4. **System Resources**: CPU, memory, network bandwidth, disk I/O

### Threat Actors

1. **Malicious Tenant**: Authenticated user attempting to access other tenants' data
2. **Unauthenticated Attacker**: External actor attempting unauthorized access
3. **Compromised Credentials**: Attacker using stolen JWT or API key
4. **Insider Threat**: Admin with elevated privileges abusing access

### Attack Vectors

#### Critical (Mitigated)

- **SQL Injection**: Attacker manipulates queries to access/modify unauthorized data
  - _Mitigation_: All queries use parameterized statements (sqlx with compile-time checks)
  - _Verification_: Integration test `test_sql_injection_resistance`

- **Cross-Tenant Data Access**: Tenant A accesses Tenant B's resources
  - _Mitigation_: Tenant context enforced at database layer, validated at API layer
  - _Verification_: Integration test `test_cross_tenant_api_fuzzing`

- **JWT Attacks** (Algorithm confusion, signature stripping, expiry bypass):
  - _Mitigation_: Strict JWT validation (alg, exp, iss, aud)
  - _Verification_: Unit tests `test_jwt_alg_none_rejected`, `test_jwt_expired_rejected`, `test_jwt_wrong_issuer_rejected`

- **Executor Cross-Tenant Code Execution**: Task from Tenant A executed by Tenant B's executor
  - _Mitigation_: Executor-tenant binding validation at task assignment
  - _Verification_: Integration test `test_executor_rejects_wrong_tenant_task`

#### High (Mitigated)

- **Rate Limit Bypass**: Attacker exhausts resources or performs DoS
  - _Mitigation_: Per-tenant rate limiting with isolated buckets
  - _Verification_: Unit test `test_rate_limit_bucket_isolation`

- **Information Disclosure**: Error messages leak sensitive implementation details
  - _Mitigation_: Sanitized error responses, no stack traces in production
  - _Verification_: Helper function `assert_no_information_disclosure`

- **Audit Log Tampering**: Attacker manipulates or deletes audit trails
  - _Mitigation_: Append-only audit events with tenant scoping
  - _Verification_: Unit test `test_audit_log_completeness`

#### Medium (Monitored)

- **Timing Attacks**: Attacker uses response timing to infer secrets
  - _Mitigation_: Constant-time comparison for API key validation
  - _Note_: JWT validation uses standard libraries (jsonwebtoken crate)

- **Session Fixation**: Attacker forces victim to use known session ID
  - _Mitigation_: JWT-based stateless authentication (no server-side sessions)

---

## Security Architecture

### Layered Security Model

```
┌─────────────────────────────────────────────────────────────┐
│                       REST API (Axum)                       │
├─────────────────────────────────────────────────────────────┤
│  Layer 1: Authentication (JWT/API Key)                      │
│           - Algorithm restriction (HS256 only)              │
│           - Expiry validation                               │
│           - Issuer/audience validation                      │
├─────────────────────────────────────────────────────────────┤
│  Layer 2: Tenant Resolution (Middleware)                    │
│           - Extract tenant from JWT claims                  │
│           - Inject TenantContext into request               │
│           - Reject invalid/missing tenant                   │
├─────────────────────────────────────────────────────────────┤
│  Layer 3: Rate Limiting (Middleware)                        │
│           - Per-tenant sliding window                       │
│           - Independent bucket isolation                    │
├─────────────────────────────────────────────────────────────┤
│  Layer 4: API Handlers                                      │
│           - Extract TenantContext from extensions           │
│           - Pass to database layer                          │
├─────────────────────────────────────────────────────────────┤
│  Layer 5: Database Access (Store Layer)                     │
│           - All queries include tenant_id in WHERE clause   │
│           - Parameterized queries only (SQL injection proof)│
│           - Executor-tenant binding validation              │
├─────────────────────────────────────────────────────────────┤
│  Layer 6: Audit Logging                                     │
│           - Security events logged with tenant context      │
│           - Auth failures, access denials, rate limits      │
└─────────────────────────────────────────────────────────────┘
```

### Defense in Depth

Each layer provides independent security controls:

1. **Authentication Layer**: Rejects invalid credentials before processing
2. **Tenant Layer**: Ensures all requests have valid tenant context
3. **Rate Limit Layer**: Prevents resource exhaustion per-tenant
4. **Database Layer**: Final enforcement of tenant isolation
5. **Audit Layer**: Records all security-relevant events for forensics

No single layer failure compromises security due to overlapping controls.

---

## Authentication

### JWT Token Validation

JWT tokens are validated with strict security settings defined in `crates/ah-rest-server/src/auth.rs`.

#### Required Claims

- `exp` (Expiry): Always required, validated with 60-second clock skew leeway
- `tenant_id` (Custom): Required in multi-tenant mode for tenant binding
- `iss` (Issuer): Required when `AuthConfig.jwt_issuers` is configured
- `aud` (Audience): Required when `AuthConfig.jwt_audiences` is configured

#### Security Controls

1. **Algorithm Restriction**:
   - Only HS256 (HMAC with SHA-256) is accepted
   - Tokens with `alg: none` are rejected (CVE-2015-2951 prevention)
   - Prevents algorithm confusion attacks

   ```rust
   let mut validation = Validation::new(Algorithm::HS256);
   ```

2. **Expiry Validation**:
   - `exp` claim must be present and in the future
   - 60-second leeway for clock skew
   - Expired tokens rejected with "JWT token has expired"

   ```rust
   validation.validate_exp = true;
   validation.leeway = 60;
   ```

3. **Issuer Validation** (Optional but Recommended):
   - When configured, `iss` claim must match one of the expected issuers
   - Prevents tokens from other services being accepted

   ```rust
   if let Some(issuers) = &self.jwt_issuers {
       validation.set_issuer(issuers);
       required_claims.push("iss".to_string());
   }
   ```

4. **Audience Validation** (Optional but Recommended):
   - When configured, `aud` claim must match one of the expected audiences
   - Ensures tokens are intended for this service

   ```rust
   if let Some(audiences) = &self.jwt_audiences {
       validation.set_audience(audiences);
       required_claims.push("aud".to_string());
   }
   ```

#### Token Structure

```json
{
  "sub": "user-id",
  "exp": 1704067200,
  "iss": "auth.example.com",
  "aud": "agent-harbor-api",
  "tenant_id": "123e4567-e89b-12d3-a456-426614174000",
  "project_id": "optional-project-scope",
  "roles": ["user", "admin"]
}
```

### API Key Authentication

API keys provide backward-compatible authentication for legacy clients.

**Security Controls**:

- Constant-time comparison to prevent timing attacks
- Single-use per request (no session state)
- Automatically mapped to default tenant in multi-tenant mode

**Note**: API key authentication is transitional. Future versions will require JWT with tenant binding for all multi-tenant deployments.

---

## Authorization and Tenant Isolation

### Tenant Context Enforcement

Every request is processed under a specific **TenantContext** that determines data visibility.

#### Tenant Resolution Flow

1. **Single-User Mode** (SQLite default):
   - No authentication required
   - All requests automatically use default tenant (nil UUID)
   - Safe for local/personal deployments

2. **Multi-Tenant Mode** (PostgreSQL default):
   - JWT authentication required
   - `tenant_id` claim extracted from JWT
   - Invalid/missing tenant_id → 403 Forbidden

#### Database-Layer Enforcement

All database queries include `tenant_id` in WHERE clauses:

```sql
SELECT * FROM tasks WHERE id = ? AND tenant_id = ?
UPDATE sessions SET status = ? WHERE id = ? AND tenant_id = ?
DELETE FROM drafts WHERE id = ? AND tenant_id = ?
```

**Why**: Prevents cross-tenant access even if API layer is bypassed.

#### Cross-Tenant Access Prevention

- **By ID Lookup**: Returns 404 (not found) instead of 403 (forbidden) to avoid leaking resource existence
- **List Operations**: Only return resources belonging to the requesting tenant
- **Foreign Key References**: Validated to ensure related resources share tenant

### Executor-Tenant Binding

Executors (workers running agent code) are bound to a specific tenant at enrollment.

**Security Controls**:

- Executors can only process tasks from their bound tenant
- Task-executor tenant mismatch rejected at assignment time
- Fleet membership requires tenant homogeneity

**Rationale**: Prevents malicious cross-tenant code execution where Tenant A's task runs on Tenant B's infrastructure.

**Validation**:

```rust
pub fn validate_task_executor_tenant(
    task_tenant: &str,
    executor_tenant: &str,
) -> Result<(), TenantValidationError> {
    if task_tenant != executor_tenant {
        return Err(TenantValidationError::TaskExecutorMismatch { ... });
    }
    Ok(())
}
```

---

## Rate Limiting

### Per-Tenant Rate Limiting

Rate limits are applied independently per tenant to prevent:

- Denial-of-service attacks affecting other tenants
- Resource exhaustion by a single tenant
- "Noisy neighbor" problems in multi-tenant deployments

**Implementation**: `crates/ah-rest-server/src/middleware/rate_limit.rs`

#### Bucket Key Strategy

Rate limit buckets are keyed by:

- `tenant:<tenant_id>` for authenticated multi-tenant requests
- `ip:<client_ip>` for unauthenticated requests (fallback)

**Why tenant-based**: Prevents an attacker from bypassing rate limits by rotating IP addresses while using the same credentials.

#### Configuration

```rust
pub struct RateLimitConfig {
    pub requests_per_minute: u32,  // Default: 60
    pub burst_size: u32,            // Default: 10
}
```

#### Sliding Window Algorithm

- Counts requests in the last 60 seconds
- Removes expired entries on each check
- Allows burst up to `burst_size`

**Example**:

```
Tenant A makes 100 requests → rate limited
Tenant B makes 10 requests → succeeds (independent bucket)
```

---

## Audit Logging

All security-relevant operations are logged to the `audit_events` table for forensics and compliance.

**Implementation**: `crates/ah-rest-server/src/security_audit.rs`

### Logged Events

| Event Type          | Description                           | Trigger Conditions                      |
| ------------------- | ------------------------------------- | --------------------------------------- |
| `AuthSuccess`       | Successful authentication             | Valid JWT/API key                       |
| `AuthFailure`       | Failed authentication attempt         | Invalid/expired JWT, wrong API key      |
| `AuthzFailure`      | Authorization denied (access control) | Authenticated but lacking permissions   |
| `RateLimitExceeded` | Rate limit exceeded                   | Too many requests in time window        |
| `TenantSwitch`      | Tenant context change                 | JWT with different tenant than previous |
| `ResourceCreated`   | Security-relevant resource created    | Task, session created                   |
| `ResourceDeleted`   | Security-relevant resource deleted    | Task, session deleted                   |
| `ApiAccess`         | Sensitive API endpoint accessed       | Admin operations                        |

### Audit Log Structure

Each audit event includes:

- **Timestamp**: Precise time of event (UTC)
- **Event Type**: One of the types above
- **Tenant ID**: Tenant context (for isolation)
- **Session ID**: Associated session (if applicable)
- **Client IP**: Source IP address
- **Subject**: User ID (from JWT `sub` claim)
- **Details**: Structured JSON with event-specific fields

### Usage Example

```rust
let logger = SecurityAuditLogger::new(db, &tenant_ctx);

// Log failed authentication
logger.log_auth_failure(
    "192.168.1.100",
    "JWT token has expired",
    Some("user-123")
).await?;

// Log rate limit exceeded
logger.log_rate_limit_exceeded(
    "10.0.0.5",
    "tenant:123e4567-e89b-12d3-a456-426614174000"
).await?;
```

### Querying Audit Logs

Audit logs are tenant-scoped:

```rust
let store = AuditEventStore::new(db.pool(), &tenant_ctx);
let filter = AuditEventFilter {
    event_type: Some(AuditEventType::AuthFailure),
    start_timestamp: Some(yesterday),
    end_timestamp: Some(now),
    ..Default::default()
};
let events = store.list(&filter).await?;
```

---

## Input Validation

### SQL Injection Prevention

All database queries use **parameterized statements** with sqlx:

```rust
sqlx::query("SELECT * FROM tasks WHERE id = ? AND tenant_id = ?")
    .bind(&task_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await?
```

**Never** construct queries with string interpolation:

```rust
// ❌ WRONG - vulnerable to SQL injection
let query = format!("SELECT * FROM tasks WHERE id = '{}'", user_input);

// ✅ CORRECT - parameterized query
sqlx::query("SELECT * FROM tasks WHERE id = ?").bind(user_input)
```

#### Dynamic Queries (LIMIT/OFFSET)

LIMIT and OFFSET cannot use bind parameters (database limitation). Validation is explicit:

```rust
if let Some(limit) = filter.limit {
    if limit < 0 || limit > 10000 {
        return Err(Error::generic("Invalid limit value"));
    }
    sql.push_str(&format!(" LIMIT {}", limit));
}
```

**Rationale**: Integers are validated to prevent injection via type coercion.

### Path Traversal Prevention

User-supplied paths are validated before filesystem access:

- No `..` (parent directory) components allowed
- Paths must be within workspace root
- Symlinks are not followed outside workspace

### UUID Validation

Tenant IDs and resource IDs must be valid UUIDs:

```rust
pub fn new(id: &str) -> Result<Self, TenantIdError> {
    Uuid::parse_str(id)
        .map(|uuid| TenantId(uuid.to_string()))
        .map_err(|_| TenantIdError::InvalidFormat)
}
```

**Rejects**: `"../../../etc/passwd"`, `"'; DROP TABLE--"`, `"not-a-uuid"`

---

## Security Controls Summary

| Control                     | Implementation                     | Testing                                   |
| --------------------------- | ---------------------------------- | ----------------------------------------- |
| SQL Injection Prevention    | Parameterized queries (sqlx)       | `test_sql_injection_resistance`           |
| JWT Algorithm Confusion     | Algorithm restriction (HS256 only) | `test_jwt_alg_none_rejected`              |
| JWT Expiry Bypass           | Strict exp validation              | `test_jwt_expired_rejected`               |
| JWT Issuer Validation       | iss claim validation               | `test_jwt_wrong_issuer_rejected`          |
| Tenant Isolation            | Database-layer WHERE clauses       | `test_cross_tenant_api_fuzzing`           |
| Cross-Tenant Code Execution | Executor-tenant binding            | `test_executor_rejects_wrong_tenant_task` |
| Rate Limit Bypass           | Per-tenant sliding window          | `test_rate_limit_bucket_isolation`        |
| Information Disclosure      | Sanitized error messages           | `assert_no_information_disclosure`        |
| Audit Log Completeness      | Security events logged             | `test_audit_log_completeness`             |
| Constant-Time Comparison    | API key validation                 | `test_constant_time_compare_*`            |

---

## Deployment Modes

### Single-User Mode (Default for SQLite)

**Use Case**: Local development, personal deployments, single-tenant production

**Security Model**:

- No authentication required
- All requests use default tenant (nil UUID)
- Suitable for trusted local environments

**Risk Profile**: Low (assumes trusted network)

**Configuration**:

```rust
ServerConfig {
    deployment_mode: DeploymentMode::SingleUser,
    ..Default::default()
}
```

### Multi-Tenant Mode (Default for PostgreSQL)

**Use Case**: Production SaaS, shared hosting, multi-org deployments

**Security Model**:

- JWT authentication required for all requests
- Tenant ID extracted from JWT claims
- Per-tenant rate limiting
- Executor-tenant binding enforced

**Risk Profile**: High (assumes untrusted network, adversarial tenants)

**Configuration**:

```rust
ServerConfig {
    deployment_mode: DeploymentMode::MultiTenant,
    jwt_secret: Some(env::var("JWT_SECRET")?),
    jwt_issuers: Some(vec!["https://auth.example.com".to_string()]),
    jwt_audiences: Some(vec!["agent-harbor-api".to_string()]),
    ..Default::default()
}
```

---

## Security Testing

### Unit Tests

Located in each module's `#[cfg(test)]` section:

- **JWT Validation**: `crates/ah-rest-server/src/auth.rs`
  - `test_jwt_alg_none_rejected`
  - `test_jwt_expired_rejected`
  - `test_jwt_wrong_issuer_rejected`

- **Rate Limiting**: `crates/ah-rest-server/src/middleware/rate_limit.rs`
  - `test_rate_limit_bucket_isolation`
  - `test_rate_limit_sliding_window`

- **Audit Logging**: `crates/ah-rest-server/src/security_audit.rs`
  - `test_audit_log_completeness`
  - `test_audit_log_tenant_isolation`

### Integration Tests

Located in `crates/ah-rest-server/tests/tenant_isolation.rs`:

- **SQL Injection**: `test_sql_injection_resistance`
  - Tests 11+ injection patterns across multiple endpoints
  - Verifies parameterized queries prevent execution

- **Cross-Tenant Fuzzing**: `test_cross_tenant_api_fuzzing`
  - Tests 14+ tenant ID manipulation patterns
  - Verifies tenant isolation cannot be bypassed

- **Rate Limiting**: `test_rate_limit_per_tenant_isolation`
  - Verifies tenant A's exhaustion doesn't affect tenant B

### Running Security Tests

```bash
# Run all tests
just test-rust

# Run only security-related tests
cargo test --package ah-rest-server --lib auth
cargo test --package ah-rest-server --test tenant_isolation

# Run with detailed output
cargo test --package ah-rest-server -- --nocapture test_sql_injection
```

### Continuous Security Validation

CI/CD pipeline (`prek run`) executes:

1. Rust test suite (unit + integration)
2. Linter checks (clippy with security lints)

Whoever promotes `agents` to `dev` also runs `just check-cargo-deny`, which
checks the Rust dependencies against a pinned advisory database
([specs/Dependency-Advisories.md](../specs/Dependency-Advisories.md)).

---

## Incident Response

### Security Event Monitoring

Monitor audit logs for suspicious patterns:

```sql
-- Failed authentication attempts from same IP
SELECT client_ip, COUNT(*) as attempts
FROM audit_events
WHERE event_type = 'AuthFailure'
  AND timestamp > NOW() - INTERVAL '1 hour'
GROUP BY client_ip
HAVING COUNT(*) > 10;

-- Cross-tenant access attempts (should be zero)
SELECT *
FROM audit_events
WHERE event_type = 'AuthzFailure'
  AND reason LIKE '%tenant%';

-- Rate limit exceeded by tenant
SELECT tenant_id, COUNT(*) as rate_limit_events
FROM audit_events
WHERE event_type = 'RateLimitExceeded'
  AND timestamp > NOW() - INTERVAL '1 day'
GROUP BY tenant_id
ORDER BY rate_limit_events DESC;
```

### Responding to Breaches

1. **Isolate**: Revoke compromised JWT secrets, rotate credentials
2. **Investigate**: Query audit logs for scope of unauthorized access
3. **Contain**: Block attacker IPs, disable compromised tenant accounts
4. **Recover**: Restore from backups if data integrity compromised
5. **Learn**: Update threat model, add new security tests

### Contact

For security issues, contact: **<security@agent-harbor.dev>**

**PGP Key**: (TODO: Add public key fingerprint)

---

## References

### Standards and Best Practices

- [OWASP Top 10 (2021)](https://owasp.org/Top10/)
- [JWT Security Best Practices (RFC 8725)](https://tools.ietf.org/html/rfc8725)
- [Auth0: Critical JWT Vulnerabilities](https://auth0.com/blog/critical-vulnerabilities-in-json-web-token-libraries/)
- [CWE-89: SQL Injection](https://cwe.mitre.org/data/definitions/89.html)
- [CWE-352: CSRF](https://cwe.mitre.org/data/definitions/352.html)

### Internal Documentation

- `specs/Multi-Tenant-Access-Point.status.org` - Implementation roadmap
- `specs/Proposed-Database-Schema.md` - Database design
- `crates/ah-rest-server/src/auth.rs` - Authentication implementation
- `crates/ah-rest-server/src/middleware/tenant.rs` - Tenant middleware
- `crates/ah-local-db/src/models.rs` - Database layer with tenant scoping

---

**Document Version**: 1.0
**Last Updated**: 2025-02-08
**Authors**: Agent Harbor Security Team
**Review Date**: 2025-05-08 (Quarterly review recommended)
