# M14-SEC: Security Review Report - Admin Dashboard Backend API

**Review Date:** 2026-02-10
**Reviewer:** Claude Opus 4.5
**Components Reviewed:**

- `platform/crates/ah-admin-api/src/lib.rs` (Router configuration and OpenAPI)
- `platform/crates/ah-admin-api/src/tenants.rs` (Tenant CRUD operations)
- `platform/crates/ah-admin-api/src/api_keys.rs` (API key generation and management)
- `platform/crates/ah-admin-api/src/quotas.rs` (Quota management)
- `platform/crates/ah-admin-api/src/audit.rs` (Audit log querying)
- `platform/crates/ah-admin-api/src/usage.rs` (Usage statistics)
- `platform/crates/ah-admin-api/src/models.rs` (Request/response models and validation)

**Status:** PASS WITH CRITICAL FIXES APPLIED

**Admin Auth Remediation Update:** 2026-05-26

> **Correction.** Admin operations are audited: every mutation of a tenant, an
> API key or a quota writes an `audit_events` row naming the admin token's
> fingerprint, in the transaction of the mutation
> (`record_admin_audit_event_on`, `platform/crates/ah-admin-api/src/audit.rs`).
> § 6 and the "Incomplete Audit Logging" items below describe no current code.
> `list_api_keys` lists a tenant's keys, and the portal's key check refuses a
> revoked or expired key (`platform/crates/ah-admin-api/src/portal/auth.rs`),
> so § 10 and recommendation 4 are done.

## Executive Summary

This security review evaluates the Admin Dashboard Backend API implementation (M14), which provides REST API endpoints for administering multi-tenant Agent Harbor deployments. The implementation includes tenant management, quota configuration, API key generation, usage statistics, and audit log querying.

**Critical Issues Found and Fixed:**

1. **SQL Injection in `list_tenants`** - LIMIT and OFFSET values were directly interpolated into SQL query string
2. **SQL Injection in `query_audit_logs`** - LIMIT and OFFSET values were directly interpolated into SQL query string
3. **Weak Random Number Generator for API Keys** - Used `rand::thread_rng()` instead of cryptographically secure `OsRng`
4. **Missing Authentication Middleware** - Admin routes now require explicit admin bearer token authentication

**Design Issues Requiring Future Work:**

1. **Missing Role-Based Authorization** - Admin bearer tokens grant super-admin access; scoped admin roles are not implemented
2. **Missing Rate Limiting** - Admin API does not integrate with existing rate limiting middleware
3. **Missing CSRF Protection** - State-changing endpoints lack CSRF tokens
4. **Incomplete Audit Logging** - Admin operations are not logged to the audit trail

**Overall Assessment:** After applying the critical fixes and the 2026-05-26 admin authentication remediation, the implementation requires explicit admin bearer token authentication for tenant, quota, usage, audit-log, and API-key routes. Additional hardening remains required before broad exposure, including rate limiting, admin operation audit logging, and scoped admin authorization if delegated administration is needed.

## Security Checklist Results

### 1. Admin Authentication and Authorization - PASS WITH FOLLOW-UP

**Finding:** The original Admin API endpoints did not implement any authentication or authorization checks. The code contained documentation claiming "Requires admin role authentication" but no middleware enforced this.

**Original Evidence:**

```rust
// From lib.rs - No authentication middleware applied
let api_routes = Router::new()
    .route("/tenants", get(tenants::list_tenants))
    .route("/tenants", post(tenants::create_tenant))
    // ... all routes accessible without authentication
    .with_state(state);
```

**Fix Applied 2026-05-26:**

- Added router-level admin bearer token middleware in `platform/crates/ah-admin-api/src/auth.rs`
- Added explicit `AdminAuthConfig` and `create_admin_router_with_auth`
- Made the production binary require `ADMIN_API_BEARER_TOKENS` / `--admin-bearer-tokens`
- Kept the default library router fail-closed with no accepted tokens
- Added regression coverage for unauthenticated, malformed, and wrong-token requests across tenant CRUD, quota updates, usage/audit reads, and API-key creation/list/revocation

**Severity:** HIGH (fixed for authentication)

**Risk:** Any client with network access to the admin API can:

- Create, modify, or delete any tenant
- Generate API keys for any tenant
- View all audit logs and usage statistics
- Modify quotas for any tenant

**Remaining Recommendation:**

1. Add role-based access control if delegated administration is needed
2. Consider scoped admin access (tenant-admin vs super-admin)
3. Continue deploying only over TLS and with operational secret management for admin bearer tokens

**Status:** Fixed for required admin authentication. Scoped/role-based authorization remains future work.

### 2. Tenant Isolation - PASS WITH CONCERNS

**Finding:** The API properly validates tenant UUIDs using `TenantId::new()` which rejects malformed UUIDs. SQL queries use parameterized queries for tenant lookups.

**Evidence:**

```rust
// UUID validation prevents IDOR attacks with malformed IDs
let _tenant_id = TenantId::new(&id)?;

// Parameterized query for tenant lookup
let row = sqlx::query("SELECT ... FROM tenants WHERE id = ?")
    .bind(&id)
    .fetch_optional(state.db.pool())
    .await?;
```

**Concern:** Without authentication, there's no concept of "tenant scope" for admins. A super-admin model is assumed where any authenticated admin can manage all tenants. This may not be appropriate for delegated administration scenarios.

**Severity:** LOW (informational)

**Recommendation:** Document the security model explicitly. Consider adding tenant-scoped admin roles if delegated administration is needed.

**Status:** PASS

### 3. API Key Security - PASS (After Fix)

**Finding:** API keys are properly hashed with Argon2id before storage. Keys have 256-bit entropy and are only returned once during creation.

**Issue Found and Fixed:** The original implementation used `rand::thread_rng()` which, while seeded from system entropy, is a PRNG and may not provide continuous cryptographic randomness in all scenarios.

**Fix Applied:**

```rust
// Before (potentially weak)
use rand::Rng;
let mut rng = rand::thread_rng();
let bytes: [u8; 32] = rng.gen();

// After (cryptographically secure)
use rand::RngCore;
let mut bytes = [0u8; 32];
OsRng.fill_bytes(&mut bytes);
```

**Positive Findings:**

- Argon2id hashing with random salt (line 63-73 in api_keys.rs)
- Key prefix extraction for display without exposing full key
- Only hash stored in database, plaintext returned only once
- Keys can be revoked and revoked keys are marked inactive

**Severity of Fix:** MEDIUM (upgraded to use cryptographically secure RNG)

**Status:** PASS (after fix)

### 4. Input Validation - PASS (After Fixes)

**Critical SQL Injection Vulnerabilities Found and Fixed:**

**Issue 1: `list_tenants` in tenants.rs**

```rust
// Before (VULNERABLE)
let query = format!(
    "SELECT ... LIMIT {} OFFSET {}",
    pagination.limit + 1,
    offset
);
let rows = sqlx::query(&query).fetch_all(...).await?;

// After (SECURE)
let rows = sqlx::query(
    "SELECT ... LIMIT ? OFFSET ?"
)
.bind(limit_with_extra)
.bind(offset_val)
.fetch_all(...).await?;
```

**Issue 2: `query_audit_logs` in audit.rs**

```rust
// Before (VULNERABLE)
let select_query = format!(
    "SELECT ... LIMIT {} OFFSET {}",
    query.limit, query.offset
);

// After (SECURE)
let select_query = format!(
    "SELECT ... LIMIT ? OFFSET ?"
);
select_q = select_q.bind(query.limit as i64);
select_q = select_q.bind(query.offset as i64);
```

**Other Input Validation (Already Secure):**

- Tenant name: 1-255 character length validation
- Tenant slug: Regex validation for lowercase alphanumeric with hyphens
- Pagination: Limit validated to 1-100 range
- Audit log limit: Validated to 1-1000 range
- UUID format: Validated by `TenantId::new()`

**Severity of Fixes:** CRITICAL (SQL injection prevention)

**Status:** PASS (after fixes)

### 5. Rate Limiting - FAIL (Not Implemented)

**Finding:** The Admin API does not integrate with the rate limiting middleware present in `ah-rest-server`. Admin endpoints can be called without any rate limiting.

**Evidence:** The `create_admin_router` function in `lib.rs` does not apply any rate limiting layer.

**Severity:** MEDIUM

**Risk:**

- Brute force attacks on tenant creation/deletion
- API key generation abuse
- DoS attacks against admin functionality

**Recommendation:**

1. Apply the existing `RateLimitState` middleware from `ah-rest-server`
2. Consider stricter rate limits for admin endpoints (e.g., 30/minute vs 100/minute for regular API)
3. Add exponential backoff for failed operations

**Status:** Not fixed - requires integration work

### 6. Audit Logging - PARTIAL (Design Issue)

**Finding:** The Admin API provides endpoints to QUERY audit logs but does NOT LOG admin operations themselves to the audit trail.

**Evidence:** Admin operations like tenant creation, deletion, API key generation, and quota changes are logged only via `tracing::info!` for debugging, not to the `audit_events` database table.

```rust
// Current logging (debug only)
info!("Created tenant {} ({})", tenant_id, request.slug);
info!("Soft-deleted tenant {}", id);
info!("Created API key {} for tenant {}", key_id, id);
```

**Severity:** MEDIUM

**Risk:**

- No audit trail of who made administrative changes
- Cannot investigate security incidents involving admin access
- Compliance requirements may not be met

**Recommendation:**

1. Add `AdminAuditEvent` struct with actor identity
2. Log all state-changing operations to `audit_events` table
3. Include admin user ID, IP address, and operation details
4. Consider separate admin audit table for sensitive operations

**Status:** Not fixed - requires design decision

### 7. Response Security - PASS

**Finding:** API responses properly avoid disclosing sensitive information.

**Positive Findings:**

- Plaintext API keys returned only once during creation
- API key list shows only prefix (`ah_a1b2c3d4...`), not full key
- Error responses for database errors show generic message, log full error internally
- Deleted tenants remain accessible for audit but marked as deleted

**Evidence:**

```rust
// Error handling hides internal details
AdminApiError::Database(err) => {
    error!("Database error: {}", err);  // Logged internally
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")  // Generic response
}
```

**Status:** PASS

### 8. CSRF Protection - FAIL (Not Implemented)

**Finding:** State-changing endpoints (POST, PUT, DELETE) do not implement CSRF protection.

**Severity:** MEDIUM (mitigated if API-only with no browser access)

**Risk:** If the admin dashboard is accessed via a browser, attackers could trick authenticated admins into making unwanted changes.

**Recommendation:**

1. If browser-based: Implement CSRF tokens using `tower-cookies` and double-submit pattern
2. If API-only: Document that clients must not include cookies and use header-based authentication only
3. Consider `SameSite=Strict` cookie attribute for session cookies

**Status:** Not fixed - depends on deployment model

## Additional Findings

### 9. Missing Tenant Existence Validation Consistency

**Finding:** Some endpoints check tenant existence inconsistently. For example, `revoke_api_key` checks if the API key exists but could be more efficient by checking tenant first.

**Severity:** LOW (Informational)

**Status:** No action required

### 10. API Key Expiration Not Enforced

**Finding:** The API allows setting `expires_at` on API keys, but there's no evidence of expiration enforcement during key validation. The `list_api_keys` endpoint returns empty results (TODO placeholder).

**Severity:** LOW (Incomplete feature)

**Recommendation:**

1. Complete the API key listing implementation
2. Add expiration checking in key validation flow
3. Consider background job to clean up expired keys

**Status:** Not fixed - feature incomplete

## Summary of Changes Made

| File          | Change                                                                                 | Severity Fixed |
| ------------- | -------------------------------------------------------------------------------------- | -------------- |
| `tenants.rs`  | Converted LIMIT/OFFSET from string interpolation to parameterized query                | CRITICAL       |
| `audit.rs`    | Converted LIMIT/OFFSET from string interpolation to parameterized query                | CRITICAL       |
| `api_keys.rs` | Replaced `rand::thread_rng()` with `OsRng` for cryptographically secure key generation | MEDIUM         |

## Recommendations Summary

### Must Fix Before Broad Exposure

1. **Add Rate Limiting** - Apply rate limiting middleware to prevent abuse
2. **Add Admin Audit Logging** - Log all admin operations with actor identity
3. **Add Role-Based Authorization** - If delegated administration is required, require scoped admin privileges for all admin endpoints

### Should Fix Soon

4. **Complete API Key Features** - Implement key listing and expiration enforcement
5. **Add CSRF Protection** - If browser access is planned

### Consider for Future

6. **Scoped Admin Roles** - Tenant-specific admin permissions
7. **Admin Session Management** - Track and revoke admin sessions
8. **Two-Factor Authentication** - For sensitive admin operations

## Sign-Off

This security review identified significant design gaps in authentication and authorization. The SQL injection vulnerabilities have been fixed, API key generation now uses a cryptographically secure random number generator, and the Admin API now requires explicit admin bearer authentication.

**Verdict:** CONDITIONAL PASS - Authentication is enforced, but remaining hardening work includes rate limiting, admin audit logging, and scoped admin authorization where delegated administration is needed.

**Fixes Applied:** 4 (2 CRITICAL, 1 HIGH, 1 MEDIUM)
**Outstanding Issues:** 4 (3 MEDIUM, 1 LOW)

---

_Reviewed by: Claude Opus 4.5_
_Review Date: 2026-02-10_
