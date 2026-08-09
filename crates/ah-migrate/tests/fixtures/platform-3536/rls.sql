-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- M0b forced Row-Level Security, four-role model, and transaction-scoped org
-- context — PostgreSQL ONLY (Platform-Commercial.md §7 "Tenant Isolation").
--
-- This file is applied AFTER postgres.sql so policies attach to existing
-- tables. It establishes defense-in-depth at the database plane:
--
--   1. The org-context GUC `ah.org_id`, read by `ah_security.current_org_id()`.
--      The request sets it with `SET LOCAL ah.org_id = '<org>'` INSIDE the
--      transaction (never connection-scoped) so it cannot leak across pooled
--      requests under PgBouncer transaction pooling.
--
--   2. The four-role model:
--        ah_schema_owner — NOLOGIN, owns tables + migrations.
--        ah_request      — LOGIN, NOSUPERUSER, NOBYPASSRLS, owns nothing.
--        ah_worker       — same constraints, for background workers.
--        ah_maintenance  — NOLOGIN (JIT-login), audited cross-tenant.
--      Because a table OWNER bypasses RLS unless FORCE ROW LEVEL SECURITY is
--      set, and superusers / BYPASSRLS roles bypass policies entirely, the
--      request/worker roles deliberately own nothing and lack those bits. See
--      https://www.postgresql.org/docs/current/ddl-rowsecurity.html
--
--   3. ENABLE + FORCE ROW LEVEL SECURITY on every tenant-scoped table, with a
--      USING + WITH CHECK policy of `org_id = ah_security.current_org_id()`.
--      FORCE means the policy applies even to the table owner, so a buggy
--      owner-context query still cannot cross tenants.
--
-- All statements are idempotent (guards / IF NOT EXISTS / CREATE OR REPLACE).
--
-- SCHEMA / ROLE PARAMETERISATION
-- -----------------------------------------------------------------------------
-- Object and role names are written as `@TOKEN@` placeholders that the Rust
-- migration runner substitutes before execution (see `schema::mod`). In
-- PRODUCTION the substitution is the identity mapping documented below, so the
-- executed SQL is byte-for-byte the historical hosted schema:
--   @SCHEMA@      -> public           (the data schema holding the platform tables)
--   @SEC_SCHEMA@  -> ah_security      (the org-context accessor schema)
--   @OWNER@       -> ah_schema_owner  (NOLOGIN, owns tables + migrations)
--   @REQUEST@     -> ah_request       (LOGIN request-serving role)
--   @WORKER@      -> ah_worker        (LOGIN background-worker role)
--   @MAINT@       -> ah_maintenance   (NOLOGIN audited cross-tenant role)
-- Concurrency-isolated tests instead substitute per-test-unique schema and role
-- names so parallel test processes never share cluster-global role state or the
-- `public` schema. The placeholders are pure name substitution: the security
-- semantics (FORCE RLS, NOSUPERUSER/NOBYPASSRLS, owner-bypass discipline) are
-- identical regardless of the concrete names.

-- =============================================================================
-- 1. Roles (created idempotently via DO blocks; CREATE ROLE has no IF NOT
--    EXISTS). Passwords are intentionally NOT set here — credentials are
--    provisioned out-of-band (secret manager); these roles exist so ownership
--    and the NOSUPERUSER / NOBYPASSRLS / NOCREATEROLE bits are asserted at
--    boot. Existing roles are not re-altered for those privileged bits here:
--    managed Postgres operators commonly grant the migration role CREATEROLE
--    without SUPERUSER/BYPASSRLS administration, so CREATE ROLE can establish a
--    missing safe role but ALTER ROLE ... NOSUPERUSER/NOBYPASSRLS is not
--    available on every production-compatible path.
-- =============================================================================

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '@OWNER@') THEN
        CREATE ROLE @OWNER@ NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '@REQUEST@') THEN
        CREATE ROLE @REQUEST@ LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '@WORKER@') THEN
        CREATE ROLE @WORKER@ LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '@MAINT@') THEN
        -- NOLOGIN: cross-tenant maintenance is JIT-granted + audited, not a
        -- standing login. NOBYPASSRLS so even maintenance honours policies
        -- unless an explicit, audited path elevates it.
        CREATE ROLE @MAINT@ NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE;
    END IF;
END
$$;

-- Converge only LOGIN/NOLOGIN on existing roles. The privileged safety bits
-- above are set at CREATE ROLE time for missing roles and are enforced at boot
-- by `assert_hosted_db_safe`; reasserting NOSUPERUSER/NOBYPASSRLS/NOCREATEROLE
-- here would require broader privileges than RDS-style migration owners hold.
ALTER ROLE @REQUEST@ LOGIN;
ALTER ROLE @WORKER@  LOGIN;
ALTER ROLE @OWNER@   NOLOGIN;
ALTER ROLE @MAINT@   NOLOGIN;

-- Membership of @REQUEST@ / @MAINT@ in @OWNER@. In a SINGLE-URL deployment the
-- migration owner connection is also the serving connection, so the serving
-- pool's per-connection `SET ROLE @REQUEST@` (and the admin/maintenance pool's
-- `SET ROLE @MAINT@`) must be PERMITTED for the owner role. `SET ROLE x` is
-- allowed only when the current role is a member of `x` (or a superuser). The
-- owner is NOSUPERUSER, so it must be granted membership in the request and
-- maintenance roles for the role switch to succeed. This GRANT does NOT make the
-- owner serve as @REQUEST@ by default — it only authorises the explicit,
-- idempotent `SET ROLE` the access-point runs in each pool's `after_connect`.
-- (`GRANT role` has no IF NOT EXISTS, but re-granting an existing membership is a
-- no-op, so this is idempotent.)
GRANT @REQUEST@ TO @OWNER@;
GRANT @MAINT@   TO @OWNER@;

-- SECURITY DEFINER helpers are transferred to @OWNER@ below. PostgreSQL allows
-- ALTER FUNCTION ... OWNER TO only when the current role can SET ROLE to the new
-- owner and that owner has CREATE on the function's schema; managed Postgres
-- bootstraps grant membership to the migration role out-of-band, while this
-- migration grants the schema privilege idempotently.
GRANT USAGE, CREATE ON SCHEMA @SCHEMA@ TO @OWNER@;
GRANT SELECT ON tenants, org_members, invitations TO @OWNER@;

-- The request/worker roles need to reach the schema objects but must NOT own
-- them. Grant only USAGE + DML; ownership stays with whoever ran the migration
-- (in production, @OWNER@). request/worker can read/write rows subject
-- to RLS, but cannot ALTER/DROP or disable RLS.
GRANT USAGE ON SCHEMA @SCHEMA@ TO @REQUEST@, @WORKER@;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA @SCHEMA@ TO @REQUEST@, @WORKER@;
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA @SCHEMA@ TO @REQUEST@, @WORKER@;
-- Future tables created by the schema owner inherit the same grants.
ALTER DEFAULT PRIVILEGES IN SCHEMA @SCHEMA@
    GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO @REQUEST@, @WORKER@;

-- =============================================================================
-- 2. Org-context GUC accessor. SECURITY-DEFINER-free, STABLE, with a pinned
--    empty search_path so it cannot be hijacked by a malicious search_path.
--    Reads `ah.org_id` set via `SET LOCAL` per transaction. The `true` second
--    arg to current_setting means "missing -> NULL" rather than erroring, so a
--    SELECT outside an org context returns ZERO rows (fail-closed) instead of
--    raising — the RLS policy compares org_id = NULL, which is never true.
-- =============================================================================

CREATE SCHEMA IF NOT EXISTS @SEC_SCHEMA@;

CREATE OR REPLACE FUNCTION @SEC_SCHEMA@.current_org_id()
RETURNS TEXT
LANGUAGE sql
STABLE
-- Pin search_path to nothing so the function body cannot be subverted by a
-- caller-controlled search_path (defense for SECURITY-relevant helpers).
SET search_path = pg_catalog
AS $$
    SELECT current_setting('ah.org_id', true)
$$;

-- current_org() convenience alias matching the chunk's naming.
CREATE OR REPLACE FUNCTION @SEC_SCHEMA@.current_org()
RETURNS TEXT
LANGUAGE sql
STABLE
SET search_path = pg_catalog
AS $$
    SELECT @SEC_SCHEMA@.current_org_id()
$$;

GRANT USAGE ON SCHEMA @SEC_SCHEMA@ TO @REQUEST@, @WORKER@, @MAINT@;
GRANT EXECUTE ON FUNCTION @SEC_SCHEMA@.current_org_id() TO @REQUEST@, @WORKER@, @MAINT@;
GRANT EXECUTE ON FUNCTION @SEC_SCHEMA@.current_org() TO @REQUEST@, @WORKER@, @MAINT@;

-- Create/replace SECURITY DEFINER helpers as @OWNER@ so a constrained migration
-- role can re-apply the migration after the first run. The migration role must
-- be allowed to SET ROLE @OWNER@ by the managed Postgres bootstrap.
BEGIN;
SET LOCAL ROLE @OWNER@;

-- -----------------------------------------------------------------------------
-- Membership resolution: the chicken-and-egg SECURITY DEFINER helper.
--
-- Membership/role resolution (`middleware::membership_role`/`get_member_role`,
-- `two_factor::gating_roles`) must read `org_members` BEFORE any org is chosen —
-- it is the very step that DECIDES which org the request acts in. Under the
-- request role + per-org `ah.org_id` GUC that read is impossible: `org_members`
-- is RLS-forced on `org_id = current_org_id()`, and at membership-resolution
-- time there is no org context yet (and for the "all of a user's memberships"
-- scan there can be MORE THAN ONE org). A plain `SELECT ... FROM org_members`
-- under @REQUEST@ would therefore return ZERO rows (fail-closed) and every
-- authenticated request would 403.
--
-- This SECURITY DEFINER function breaks the cycle: it runs with the DEFINER's
-- (@OWNER@'s) privileges. @OWNER@ is NOSUPERUSER/NOBYPASSRLS, receives only
-- narrow SELECT grants on the resolver tables, and has no tenant org context.
-- The owner-applicable resolver policies below therefore give this helper a
-- tightly-scoped read path while ordinary serving connections still run as
-- @REQUEST@/@WORKER@ and remain bound by `ah_tenant_isolation`.
--
-- Security properties:
--   * STABLE + SECURITY DEFINER + a PINNED search_path (`@SCHEMA@, pg_catalog`)
--     so it cannot be subverted by a caller-controlled search_path (the boot
--     assertion REQUIRES every SECURITY DEFINER function to pin search_path).
--   * Owned by @OWNER@ (the definer must be the privileged role, not @REQUEST@).
--   * EXECUTE granted only to @REQUEST@ / @WORKER@ — the serving identities.
--   * It returns ONLY rows for the supplied `p_user_id` and ONLY in ACTIVE
--     tenants, exactly matching the existing app-layer membership SQL (the
--     `tenants.status = 'active'` join in `middleware::membership_role`), so it
--     changes the QUERY PATH, never the semantics.
--
-- WHY IT LIVES IN THE DATA SCHEMA (@SCHEMA@), NOT @SEC_SCHEMA@:
--   The application's serving connections pin `search_path = <data schema>`
--   (production: `public`), and all app SQL runs UNQUALIFIED against that
--   schema. The ~15 PG test harnesses likewise pin `search_path` to the
--   per-test data schema ONLY. Defining the resolver in @SCHEMA@ therefore
--   makes it callable UNQUALIFIED (`user_memberships($1)`) from every call
--   site and every harness with ZERO search_path changes — whereas a function
--   in @SEC_SCHEMA@ is not on that search_path and would require qualifying
--   every call site (and pinning the security schema into each harness). The
--   security posture is identical: it is still SECURITY DEFINER, owned by
--   @OWNER@, search_path-pinned, and EXECUTE-granted only to the serving roles.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION @SCHEMA@.user_memberships(p_user_id TEXT)
RETURNS TABLE(org_id TEXT, role TEXT)
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = @SCHEMA@, pg_catalog
AS $$
    SELECT om.org_id::text, om.role
    FROM org_members om
    -- Cast BOTH sides to text: the schema is dual-mode — `tenants.id` is always
    -- UUID, but `org_members.org_id` may be TEXT in the standalone path (where
    -- ah-local-db creates the base tables first). A bare `t.id = om.org_id` is
    -- then `uuid = text` and fails at CREATE FUNCTION body-validation time,
    -- breaking schema application (caught by ah-rest-server's hosted_rls_boot).
    -- `::text = ::text` is valid in both modes, matching the rest of rls.sql
    -- (the tenant-isolation policies use `org_id::text = current_org_id()`).
    JOIN tenants t ON t.id::text = om.org_id::text
    WHERE om.user_id = p_user_id
      AND om.status = 'active'
      AND t.status = 'active'
$$;
GRANT EXECUTE ON FUNCTION @SCHEMA@.user_memberships(TEXT) TO @REQUEST@, @WORKER@;

-- -----------------------------------------------------------------------------
-- Invitation-by-token resolution: the second chicken-and-egg SECURITY DEFINER
-- helper (forced-RLS-at-runtime).
--
-- `accept_invitation` (POST /api/v1/auth/invite/:token/accept) is reached by a
-- user who is NOT YET a member of the inviting org, and the only key the request
-- carries is the RAW token (hashed to `token_hash`). The org the invitation
-- belongs to is INSIDE the `invitations` row — so the handler cannot pin an
-- `ah.org_id` context BEFORE it has read the row, yet `invitations` is FORCE ROW
-- LEVEL SECURITY on `org_id = current_org_id()`. Under the request role a plain
-- `SELECT ... FROM invitations WHERE token_hash = $1` therefore returns ZERO rows
-- and every acceptance 400s ("Invalid invitation token") — the same cycle the
-- membership resolver solves for `org_members`.
--
-- This function breaks the cycle the identical, audited way: a SECURITY DEFINER,
-- search_path-pinned, EXECUTE-restricted lookup that returns the SINGLE
-- invitation matching the supplied `token_hash` (a UNIQUE column), giving the
-- handler the `org_id` it then pins with `SET LOCAL ah.org_id` before claiming
-- the invitation + inserting the membership (both of which run under the normal
-- forced-RLS policies). Security properties mirror `user_memberships`:
--   * STABLE + SECURITY DEFINER + a PINNED search_path (`@SCHEMA@, pg_catalog`).
--   * Owned by @OWNER@; EXECUTE granted only to @REQUEST@ / @WORKER@.
--   * It is scoped to ONE token_hash and returns ONLY the columns the accept
--     handler needs — it never lets a caller enumerate invitations. The token is
--     a high-entropy single-use secret, so possessing its hash is the
--     authorization to read exactly that one row.
-- -----------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION @SCHEMA@.invitation_by_token(p_token_hash TEXT)
RETURNS TABLE(id TEXT, org_id TEXT, email TEXT, role TEXT, expires_at TIMESTAMPTZ, accepted_at TIMESTAMPTZ)
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = @SCHEMA@, pg_catalog
AS $$
    SELECT i.id, i.org_id::text, i.email, i.role, i.expires_at, i.accepted_at
    FROM invitations i
    WHERE i.token_hash = p_token_hash
$$;
GRANT EXECUTE ON FUNCTION @SCHEMA@.invitation_by_token(TEXT) TO @REQUEST@, @WORKER@;

COMMIT;

-- =============================================================================
-- 3. ENABLE + FORCE RLS + policy on every tenant-scoped table.
--
-- The policy is identical for all: a row is visible/writable iff its org_id
-- equals the per-transaction org context. WITH CHECK blocks INSERT/UPDATE of a
-- row into another org. FORCE makes this bind even for the table owner.
--
-- A helper DO block applies the same statements to the authoritative platform
-- tenant tables plus optional product-owned tenant tables when they exist.
-- `org_id` alone is intentionally not classification: operator control-plane
-- tables such as `org_deletion_jobs` also carry an org reference but must remain
-- available to cross-org maintenance workflows.
-- =============================================================================

DO $$
DECLARE
    t TEXT;
    tenant_tables TEXT[] := ARRAY[
        'org_members',
        'invitations',
        'subscriptions',
        'payment_methods',
        'invoices',
        'managed_executors',
        'executor_active_tasks',
        'usage_ledger',
        'entitlement_snapshots',
        'extra_entitlements',
        'billing_projection_inbox',
        'entitlement_usage_counters',
        'variable_cost_reservations',
        'org_sso_configs',
        'org_verified_domains',
        'share_participants',
        'tenant_share_policy',
        -- Product-owned durable queue. Standalone platform deployments do not
        -- create it, so the catalog guard below skips it when absent.
        'commands'
    ];
BEGIN
    FOREACH t IN ARRAY tenant_tables LOOP
        -- Optional product tables are covered only when present. The boot
        -- assertion independently treats every platform table as required and
        -- discovers the same optional table from the live catalog.
        IF NOT EXISTS (
            SELECT 1
            FROM pg_class c
            JOIN pg_namespace n ON n.oid = c.relnamespace
            JOIN pg_attribute a ON a.attrelid = c.oid
            WHERE n.nspname = '@SCHEMA@'
              AND c.relname = t
              AND c.relkind IN ('r', 'p')
              AND a.attname = 'org_id'
              AND a.attnum > 0
              AND NOT a.attisdropped
        ) THEN
            CONTINUE;
        END IF;
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        -- Drop+recreate the policy so re-running the migration converges (no
        -- CREATE POLICY IF NOT EXISTS in PostgreSQL).
        EXECUTE format('DROP POLICY IF EXISTS ah_tenant_isolation ON %I', t);
        -- The org-context GUC is bound as a string (set_config takes TEXT), so
        -- `current_org_id()` returns TEXT. `org_id` is UUID on the authoritative
        -- platform tables, so the comparison casts the column to its canonical
        -- text form: `uuid::text` is a deterministic, lower-case, hyphenated
        -- 36-char string, which matches the UUID string the application binds.
        -- Casting the COLUMN (not the GUC) also keeps the policy creatable on a
        -- pre-existing TEXT `org_id` column (text::text = text), so the boot path
        -- never fails at CREATE POLICY regardless of how the table was created.
        EXECUTE format(
            'CREATE POLICY ah_tenant_isolation ON %I '
            || 'USING (org_id::text = @SEC_SCHEMA@.current_org_id()) '
            || 'WITH CHECK (org_id::text = @SEC_SCHEMA@.current_org_id())',
            t
        );
        -- Admin-plane (M12) audited cross-tenant READ path. The maintenance role
        -- (`ah_maintenance`) — NOT the tenant request role — may read ACROSS
        -- tenants ONLY when the audited admin code path has set the
        -- transaction-local `ah.maintenance` GUC to 'on'. This is a SELECT-only
        -- permissive policy (no WITH CHECK ⇒ no writes), so the operator plane
        -- can never mutate tenant rows through it. Cross-tenant reads therefore
        -- run under the operator/maintenance role + an explicit, transaction-
        -- scoped, audited flag — never inside a tenant RLS org context. The
        -- request/worker roles never get this policy because it is restricted
        -- `TO @MAINT@`.
        EXECUTE format(
            'DROP POLICY IF EXISTS ah_maintenance_read ON %I', t
        );
        EXECUTE format(
            'CREATE POLICY ah_maintenance_read ON %I '
            || 'FOR SELECT TO @MAINT@ '
            || 'USING (current_setting(''ah.maintenance'', true) = ''on'')',
            t
        );

        -- The durable command queue is consumed by a dedicated gateway pool
        -- across every connected tenant. Grant that one background-worker role
        -- a table-specific cross-org path while retaining FORCE RLS and
        -- NOBYPASSRLS. Browser/request traffic runs as @REQUEST@ and never
        -- inherits this policy. Keeping the exception policy-scoped also makes
        -- it visible in pg_policy and independently auditable at boot.
        EXECUTE format('DROP POLICY IF EXISTS ah_gateway_dispatch ON %I', t);
        IF t = 'commands' THEN
            EXECUTE format(
                'CREATE POLICY ah_gateway_dispatch ON %I '
                || 'TO @WORKER@ USING (true) WITH CHECK (true)',
                t
            );
        END IF;
    END LOOP;
END
$$;

-- Membership-resolution read path for the SECURITY DEFINER `user_memberships`
-- function (Step 1 of forced-RLS-at-runtime). That function runs with the
-- DEFINER's privileges — i.e. as @OWNER@ — but `org_members` is RLS-protected and
-- @OWNER@ has no org context at membership-resolution time. Without an
-- owner-applicable policy the function would itself see ZERO rows, which is the
-- very chicken-and-egg it exists to solve. @OWNER@ is NOSUPERUSER NOBYPASSRLS by
-- design (the boot assertion forbids a BYPASSRLS serving identity), so it cannot
-- bypass RLS the blunt way; instead we grant the owner a tightly-scoped,
-- SELECT-ONLY (no WITH CHECK ⇒ no writes) permissive policy on `org_members`
-- only.
--
-- Why this does not widen the tenant attack surface:
--   * It is restricted `TO @OWNER@`. In production @OWNER@ is NOLOGIN and is used
--     only to run migrations; request traffic is served as @REQUEST@ (or the
--     owner connection `SET ROLE @REQUEST@` in a single-URL deployment), and
--     @REQUEST@ is NOT a member of this policy, so a tenant request still only
--     sees its own org's members via `ah_tenant_isolation`.
--   * It does NOT count toward the boot assertion's request-role policy coverage
--     (that check counts only PUBLIC or @REQUEST@-applicable policies), so it can
--     never mask a dropped `ah_tenant_isolation` policy.
--   * The function is the only audited reader: it is search_path-pinned, returns
--     ONLY the supplied user's memberships in ACTIVE tenants, and is EXECUTE-
--     granted only to @REQUEST@/@WORKER@.
DROP POLICY IF EXISTS ah_owner_membership_resolver ON org_members;
CREATE POLICY ah_owner_membership_resolver ON org_members
    FOR SELECT TO @OWNER@
    USING (true);

-- Invitation-resolution read path for the SECURITY DEFINER `invitation_by_token`
-- function. Same rationale as `ah_owner_membership_resolver` above: the resolver
-- runs as @OWNER@, `invitations` is FORCE ROW LEVEL SECURITY, and the owner has
-- no org context at token-resolution time (the org is INSIDE the row it is
-- fetching). Without an owner-applicable policy the resolver would see ZERO rows
-- — the very chicken-and-egg it exists to break. This is a tightly-scoped,
-- SELECT-ONLY (no WITH CHECK ⇒ no writes) permissive policy restricted `TO
-- @OWNER@`; @REQUEST@ is not a member, so a tenant request still only sees its
-- own org's invitations via `ah_tenant_isolation`, and it does NOT count toward
-- the boot assertion's request-role policy coverage (PUBLIC/@REQUEST@ only).
DROP POLICY IF EXISTS ah_owner_invitation_resolver ON invitations;
CREATE POLICY ah_owner_invitation_resolver ON invitations
    FOR SELECT TO @OWNER@
    USING (true);

-- The maintenance role needs USAGE on the data schema to reach its objects, and
-- SELECT on the tenant tables for its audited cross-tenant read policy to apply
-- (a policy only filters rows the role is otherwise granted to read). It
-- deliberately gets SELECT ONLY on tenant tables — never INSERT/UPDATE/DELETE —
-- so the operator plane is read-only against tenant data.
GRANT USAGE ON SCHEMA @SCHEMA@ TO @MAINT@;
GRANT SELECT ON ALL TABLES IN SCHEMA @SCHEMA@ TO @MAINT@;
ALTER DEFAULT PRIVILEGES IN SCHEMA @SCHEMA@ GRANT SELECT ON TABLES TO @MAINT@;
-- The maintenance role also reads the non-tenant `tenants` table (the customer
-- list) and appends to the immutable `admin_audit_log`.
GRANT SELECT ON tenants TO @MAINT@;
GRANT SELECT, INSERT ON admin_audit_log TO @MAINT@;
-- The two-person approval gate (`admin_approval_requests`) is operator-plane
-- state owned by the maintenance role: it INSERTs new requests, UPDATEs them
-- through the approve/execute transitions, and SELECTs them back. Unlike the
-- audit log it is mutable BY DESIGN (the lifecycle transitions), but each
-- transition is a conditional UPDATE so the invariants still hold. It is NOT a
-- tenant table, so no RLS policy applies.
GRANT SELECT, INSERT, UPDATE ON admin_approval_requests TO @MAINT@;
