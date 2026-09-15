// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable hosted migration and credential-file preflight library.
//!
//! The production executable is intentionally thin. All sequencing and
//! validation lives here so tests and deployment preflights exercise the same
//! contract as `ah-migrate` itself.

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;

use ah_platform_api::hosted_boot::{
    HostedMigrationParams, decode_kek, migrate_hosted_database, quote_ident,
};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use serde::Serialize;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, Connection, PgPool};

mod rollout_ledger;

pub use rollout_ledger::{ValidatedLegacyBridgeRollout, read_legacy_bridge_rollout};

/// The only privileged database variable accepted by the migration process.
pub const MIGRATION_DATABASE_URL_ENV: &str = "AH_MIGRATION_DATABASE_URL";
/// Organization-context signing key required by both migration and serving.
pub const ORG_CONTEXT_HMAC_KEY_ENV: &str = "AH_ORG_CONTEXT_HMAC_KEY";
/// Root-owned canonical authorization for the legacy bridge cutover.
pub const ROLLOUT_AUTHORIZATION_FILE_ENV: &str = "AH_ROLLOUT_AUTHORIZATION_FILE";
/// Canonical observed rollout evidence authorized by the separate document.
pub const ROLLOUT_EVIDENCE_FILE_ENV: &str = "AH_ROLLOUT_EVIDENCE_FILE";
/// PostgreSQL application identity for the product half of the one-shot.
pub const PRODUCT_MIGRATION_APPLICATION_NAME: &str = "ah-migrate-product";
/// PostgreSQL application identity for the platform half of the one-shot.
pub const PLATFORM_MIGRATION_APPLICATION_NAME: &str = "ah-migrate-platform";
/// PostgreSQL application identity for product tables added after the pinned
/// platform submodule's optional-table registry.
pub const PRODUCT_POLICY_APPLICATION_NAME: &str = "ah-migrate-product-policy";
/// PostgreSQL application identity for the isolated policy-only bridge phase.
pub const LEGACY_CONTEXT_MIGRATION_APPLICATION_NAME: &str = "ah-migrate-legacy-context";

/// Record the CAUSE of an opaque platform-migration failure in the log, and
/// return the deliberately cause-free [`MigrationError::PlatformMigration`].
///
/// Why the split: `MigrationError` is rendered to operators and to CLI output,
/// and the inputs it could otherwise quote — the migration database URL and its
/// password — are credentials, so the RETURNED error stays redacted. The log is
/// the recoverable channel, per
/// [specs/Public/Logging-Guidelines.md](../../specs/Public/Logging-Guidelines.md)
/// ("Never log sensitive information: API keys, passwords, tokens").
///
/// What is safe to log here: every pool this crate builds calls
/// [`ConnectOptions::disable_statement_logging`], so a `sqlx` error's `Display`
/// cannot contain the failing statement or its bound parameters — only the
/// PostgreSQL server's own diagnostic (for example `column
/// "agentharborfs_branch_id" does not exist`), which is what makes a real
/// migration failure diagnosable. See
/// <https://docs.rs/sqlx/latest/sqlx/trait.ConnectOptions.html#method.disable_statement_logging>.
/// Sites whose error value can embed the connection URL itself (URL parsing and
/// pool construction) deliberately do NOT use this helper; they keep their own
/// distinct, already-unambiguous `MigrationError` variants.
///
/// `phase` names WHICH step failed. Three distinct phases previously shared the
/// single `PlatformMigration` label, so a failure in any of them was
/// indistinguishable from the others.
fn platform_migration_failure(
    phase: &'static str,
    error: impl std::fmt::Display,
) -> MigrationError {
    tracing::warn!(
        component = "ah-migrate",
        operation = "hosted_platform_migration",
        phase,
        error = %error,
        "hosted platform migration phase failed; the returned error stays \
         redacted as MigrationError::PlatformMigration"
    );
    MigrationError::PlatformMigration
}

/// Same as [`platform_migration_failure`] for failures that have no underlying
/// error value: a structural precondition the migrator itself rejected. `detail`
/// is a compile-time constant, so it can never carry runtime data.
fn platform_migration_violation(phase: &'static str, detail: &'static str) -> MigrationError {
    tracing::warn!(
        component = "ah-migrate",
        operation = "hosted_platform_migration",
        phase,
        violation = detail,
        "hosted platform migration precondition violated; the returned error \
         stays redacted as MigrationError::PlatformMigration"
    );
    MigrationError::PlatformMigration
}

/// Product migration phase selected by the operator.
///
/// There is deliberately no `Default` implementation. The OT8 mixed-version
/// rollout cannot safely infer whether old binaries still need to restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationPhase {
    /// Upgrade only the exact released unsigned context plane after an
    /// independently authorized four-process rollout ledger passes.
    LegacySignedContext,
    /// Add only the tenants/orgs compatibility schema. This leaves the rename
    /// record absent so the exact pre-rename SQLx manifest can restart.
    SchemaOnlyExpansion,
    /// Record the already-authorized rename and apply the complete current
    /// product migration manifest. Select only after old rollback targets are
    /// retired, or for a fresh installation with no old serving fleet.
    FullCurrent,
}

impl MigrationPhase {
    /// Stable CLI/systemd spelling for the phase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacySignedContext => "legacy-signed-context",
            Self::SchemaOnlyExpansion => "schema-only-expansion",
            Self::FullCurrent => "full-current",
        }
    }
}

impl FromStr for MigrationPhase {
    type Err = MigrationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "legacy-signed-context" => Ok(Self::LegacySignedContext),
            "schema-only-expansion" => Ok(Self::SchemaOnlyExpansion),
            "full-current" => Ok(Self::FullCurrent),
            _ => Err(MigrationError::InvalidPhase),
        }
    }
}

/// Fully resolved one-shot migration configuration.
pub struct MigrationConfig {
    /// Privileged product/platform schema-owner URL. Never logged or accepted
    /// on the command line.
    pub migration_database_url: String,
    /// Exactly 32-byte organization-context signer. Its `Debug` implementation
    /// redacts key material; the bytes cross only the migration API boundary.
    pub org_context_signer: OrgContextSigner,
    /// Explicit OT8 migration phase.
    pub phase: MigrationPhase,
    /// Independently authorized rollout evidence. Required only for the
    /// policy-only legacy bridge phase and forbidden for all other phases.
    pub legacy_bridge_rollout: Option<ValidatedLegacyBridgeRollout>,
    /// Isolated platform names for integration tests. Production uses `None`.
    pub platform_names: Option<PgNames>,
}

impl MigrationConfig {
    /// Resolve the canonical migration URL from a caller-provided environment
    /// lookup without reading process globals in the reusable library.
    pub fn from_lookup(
        phase: MigrationPhase,
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, MigrationError> {
        let migration_database_url = lookup(MIGRATION_DATABASE_URL_ENV)
            .filter(|value| !value.is_empty())
            .ok_or(MigrationError::MissingMigrationCredential)?;
        if !is_postgres_url(&migration_database_url) {
            return Err(MigrationError::InvalidMigrationCredential);
        }
        let raw_org_context_key = lookup(ORG_CONTEXT_HMAC_KEY_ENV)
            .filter(|value| !value.is_empty())
            .ok_or(MigrationError::MissingOrgContextKey)?;
        let decoded =
            decode_kek(&raw_org_context_key).ok_or(MigrationError::InvalidOrgContextKey)?;
        let org_context_signer =
            OrgContextSigner::new(&decoded).map_err(|_| MigrationError::InvalidOrgContextKey)?;
        let legacy_bridge_rollout = match phase {
            MigrationPhase::LegacySignedContext => {
                let authorization = lookup(ROLLOUT_AUTHORIZATION_FILE_ENV)
                    .filter(|value| !value.is_empty())
                    .ok_or(MigrationError::MissingRolloutAuthorization)?;
                let evidence = lookup(ROLLOUT_EVIDENCE_FILE_ENV)
                    .filter(|value| !value.is_empty())
                    .ok_or(MigrationError::MissingRolloutEvidence)?;
                Some(read_legacy_bridge_rollout(
                    Path::new(&authorization),
                    Path::new(&evidence),
                )?)
            }
            MigrationPhase::SchemaOnlyExpansion | MigrationPhase::FullCurrent => {
                if lookup(ROLLOUT_AUTHORIZATION_FILE_ENV).is_some()
                    || lookup(ROLLOUT_EVIDENCE_FILE_ENV).is_some()
                {
                    return Err(MigrationError::UnexpectedRolloutEvidence);
                }
                None
            }
        };
        Ok(Self {
            migration_database_url,
            org_context_signer,
            phase,
            legacy_bridge_rollout,
            platform_names: None,
        })
    }
}

/// Sanitized, typed one-shot migration failures.
///
/// No variant stores a URL or an underlying driver error: process-level error
/// reporting therefore cannot accidentally print a credential-bearing DSN.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum MigrationError {
    /// The migration-only environment did not contain its canonical key.
    #[error("{MIGRATION_DATABASE_URL_ENV} is required in the one-shot migration process")]
    MissingMigrationCredential,
    /// The privileged URL did not select PostgreSQL.
    #[error("{MIGRATION_DATABASE_URL_ENV} must be a PostgreSQL URL")]
    InvalidMigrationCredential,
    /// The one-shot environment did not contain the signer shared with serving.
    #[error("{ORG_CONTEXT_HMAC_KEY_ENV} is required in the one-shot migration process")]
    MissingOrgContextKey,
    /// The signer secret was not an exactly 32-byte supported encoding.
    #[error("{ORG_CONTEXT_HMAC_KEY_ENV} must decode to exactly 32 bytes")]
    InvalidOrgContextKey,
    /// CLI phase spelling was unknown.
    #[error(
        "migration phase must be explicitly set to legacy-signed-context, schema-only-expansion, or full-current"
    )]
    InvalidPhase,
    /// The policy-only phase had no independent operator authorization.
    #[error("{ROLLOUT_AUTHORIZATION_FILE_ENV} is required for legacy-signed-context")]
    MissingRolloutAuthorization,
    /// The policy-only phase had no observation ledger.
    #[error("{ROLLOUT_EVIDENCE_FILE_ENV} is required for legacy-signed-context")]
    MissingRolloutEvidence,
    /// A non-policy phase attempted to consume rollout evidence.
    #[error("rollout authorization/evidence is accepted only for legacy-signed-context")]
    UnexpectedRolloutEvidence,
    /// Authorization and evidence resolved to the same inode.
    #[error("rollout authorization and evidence must be distinct files")]
    AliasedRolloutDocuments,
    /// The cutover's authorization rests on POSIX file semantics (`O_NOFOLLOW`
    /// plus the file's mode/uid/gid), which have no faithful equivalent here.
    /// Fail CLOSED rather than authorize on weaker evidence — this ledger is
    /// explicitly "never an authorization oracle", and the cutover ships as the
    /// NixOS module `nix/legacy-signed-context-bridge.nix`, so no Windows
    /// deployment exists to serve.
    #[error("the legacy signed-context rollout ledger is only supported on unix")]
    RolloutLedgerUnsupportedPlatform,

    /// The document handle or its metadata was unsafe.
    #[error("{plane} rollout document failed file-security validation")]
    UnsafeRolloutFile { plane: &'static str },
    /// The independent authorization was ambiguous or noncanonical.
    #[error("rollout authorization is not unique-key canonical JSON")]
    InvalidRolloutAuthorization,
    /// The observed evidence was ambiguous or noncanonical.
    #[error("rollout evidence is not unique-key canonical JSON")]
    InvalidRolloutEvidence,
    /// The observation did not exactly match operator authorization.
    #[error("rollout evidence does not prove the exact authorized bridge fleet")]
    UnsafeRolloutEvidence,
    /// The product migration pool could not connect.
    #[error(
        "product migration database connection failed (details withheld to protect credentials)"
    )]
    ProductConnection,
    /// Product migration/preparation failed.
    #[error("product {phase} migration failed (details withheld to protect credentials)")]
    ProductMigration { phase: &'static str },
    /// Product migration completed or failed, but its privileged pool could not
    /// be proven closed.
    #[error("product privileged database pool cleanup failed")]
    ProductCleanup,
    /// Both the primary product operation and mandatory cleanup failed.
    #[error("product {phase} migration and privileged pool cleanup both failed")]
    ProductMigrationAndCleanup { phase: &'static str },
    /// The platform authoritative schema/RLS migration or its mandatory pool
    /// cleanup failed.
    #[error("platform hosted database migration failed (details withheld to protect credentials)")]
    PlatformMigration,
    /// Exact product/platform admission or the policy cutover failed.
    #[error("legacy signed-context migration failed (details withheld to protect credentials)")]
    LegacyContextMigration,
    /// The policy cutover completed or failed but its owner pool did not close.
    #[error("legacy signed-context privileged database pool cleanup failed")]
    LegacyContextCleanup,
    /// Both the policy cutover and privileged cleanup failed.
    #[error("legacy signed-context migration and privileged pool cleanup both failed")]
    LegacyContextMigrationAndCleanup,
}

/// Run the product migration/preparation first, close its privileged pool, then
/// run the platform authoritative hosted migration.
///
/// This order is intentional: a fresh database needs the product isolation root
/// before the commercial schema is layered on top. Both operations are
/// idempotent and advisory-lock serialized, so a platform failure can safely be
/// retried without repeating an unsafe contract decision.
pub async fn run_migration(config: MigrationConfig) -> Result<(), MigrationError> {
    if config.phase == MigrationPhase::LegacySignedContext {
        if config.legacy_bridge_rollout.is_none() {
            return Err(MigrationError::MissingRolloutEvidence);
        }
        return run_legacy_signed_context(&config).await;
    }
    if config.legacy_bridge_rollout.is_some() {
        return Err(MigrationError::UnexpectedRolloutEvidence);
    }
    run_product_migration(&config.migration_database_url, config.phase).await?;

    let names = config.platform_names.clone().unwrap_or_else(PgNames::production);
    // On an established installation, repair product-owned role/ACL drift
    // before the platform migration performs its exact effective-authority
    // audit. Otherwise an unexpected grant on a product relation can prevent
    // the authoritative product convergence pass from ever running. A fresh
    // installation has no platform roles or signed-context function yet, so
    // this first pass deliberately becomes a no-op there.
    converge_session_delivery_policy(&config.migration_database_url, &names, false).await?;

    let platform_migration_url =
        migration_url_with_application_name(&config.migration_database_url)?;

    migrate_hosted_database(HostedMigrationParams {
        migration_url: platform_migration_url,
        org_context_hmac_key: config.org_context_signer.key_bytes().to_vec(),
        names: config.platform_names,
    })
    .await
    .map_err(|error| platform_migration_failure("platform_catalog", error))?;

    // The product journal is available both from the current manifest and from
    // schema-only rolling preparation. Re-run convergence after the platform
    // pass so fresh installations receive the forced-RLS layer and established
    // installations bind it to the current signed-context implementation.
    converge_session_delivery_policy(&config.migration_database_url, &names, true).await
}

async fn converge_session_delivery_policy(
    migration_database_url: &str,
    names: &PgNames,
    require_platform_prerequisites: bool,
) -> Result<(), MigrationError> {
    // Product migrations are embedded against the product `public` schema.
    // Test fixtures may place the platform catalog in a suffixed schema, but
    // that must not redirect product policy convergence away from its table.
    // Identifier derivation. These errors name a rejected role/schema
    // identifier, never a credential, so the phase label plus the rejection
    // reason is exactly what an operator needs.
    const IDENTIFIERS: &str = "policy_identifier_derivation";
    let schema =
        quote_ident("public").map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let security_schema = quote_ident(&names.sec_schema)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let owner = quote_ident(&names.owner)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let request = quote_ident(&names.request)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let worker = quote_ident(&names.worker)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let delivery_worker_name = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let delivery_worker = quote_ident(&delivery_worker_name)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let maintenance = quote_ident(&names.maintenance)
        .map_err(|error| platform_migration_failure(IDENTIFIERS, error))?;
    let table = format!("{schema}.\"session_delivery_operations\"");

    let connect_options = PgConnectOptions::from_str(migration_database_url)
        .map_err(|_| MigrationError::InvalidMigrationCredential)?
        .application_name(PRODUCT_POLICY_APPLICATION_NAME)
        .disable_statement_logging();
    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(connect_options)
        .await
        .map_err(|_| MigrationError::ProductConnection)?;

    let operation = async {
        let mut connection = pool
            .acquire()
            .await
            .map_err(|error| platform_migration_failure("policy_pool_acquire", error))?;
        sqlx::migrate::Migrate::lock(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_migration_lock", error))?;
        let policy_result = async {
            let relation: Option<(bool, bool)> = sqlx::query_as(
                "SELECT TRUE, EXISTS (\
                     SELECT 1 FROM pg_catalog.pg_attribute attribute \
                     WHERE attribute.attrelid = relation.oid \
                       AND attribute.attname = 'org_id' \
                       AND attribute.attnum > 0 AND NOT attribute.attisdropped) \
                 FROM pg_catalog.pg_class relation \
                 JOIN pg_catalog.pg_namespace namespace ON namespace.oid = relation.relnamespace \
                 WHERE namespace.nspname = $1 \
                   AND relation.relname = 'session_delivery_operations' \
                   AND relation.relkind IN ('r', 'p')",
            )
            .bind("public")
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_relation_probe", error))?;
            let Some((_exists, has_org_id)) = relation else {
                return Ok(());
            };
            if !has_org_id {
                return Err(platform_migration_violation(
                    "policy_relation_probe",
                    "public.session_delivery_operations exists without an org_id column",
                ));
            }

            let platform_prerequisites: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $1) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $2) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $3) \
                     AND EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = $4) \
                     AND EXISTS ( \
                       SELECT 1 FROM pg_catalog.pg_proc routine \
                       JOIN pg_catalog.pg_namespace namespace \
                         ON namespace.oid = routine.pronamespace \
                       WHERE namespace.nspname = $5 \
                         AND routine.proname = 'current_org_id' \
                         AND routine.pronargs = 0)",
            )
            .bind(&names.owner)
            .bind(&names.request)
            .bind(&names.worker)
            .bind(&names.maintenance)
            .bind(&names.sec_schema)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_prerequisite_probe", error))?;
            if !platform_prerequisites {
                return if require_platform_prerequisites {
                    Err(platform_migration_violation(
                        "policy_prerequisite_probe",
                        "a platform role or the signed org-context function is absent after \
                         the authoritative platform migration",
                    ))
                } else {
                    Ok(())
                };
            }

            let mut transaction = connection
                .begin()
                .await
                .map_err(|error| platform_migration_failure("policy_transaction_begin", error))?;
            let result = async {
                // The platform worker's relation registry is deliberately
                // exact. Keep this newer product-owned journal on a dedicated
                // role which inherits the platform worker's already-audited
                // capabilities, but never gives the platform role authority on
                // a relation absent from its pinned registry.
                //
                // A production migration login has CREATEROLE but is neither a
                // superuser nor a replication/BYPASSRLS administrator. It can
                // establish the safe bits when creating this role, but cannot
                // issue ALTER ROLE ... NOSUPERUSER/NOREPLICATION/NOBYPASSRLS.
                // Validate every privileged bit before mutating memberships,
                // then converge only the ordinary LOGIN/INHERIT attributes.
                sqlx::raw_sql(&format!(
                    "DO $ah_delivery_role$ \
                     DECLARE related_role name; role_is_safe boolean; \
                             compatible_creator_edges bigint; \
                     BEGIN \
                       IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles \
                                      WHERE rolname = '{delivery_worker_name}') THEN \
                         CREATE ROLE {delivery_worker} LOGIN NOSUPERUSER NOCREATEDB \
                           NOCREATEROLE INHERIT NOREPLICATION NOBYPASSRLS; \
                       END IF; \
                       SELECT NOT rolsuper AND NOT rolcreatedb AND NOT rolcreaterole \
                                AND NOT rolreplication AND NOT rolbypassrls \
                         INTO role_is_safe \
                         FROM pg_catalog.pg_roles \
                         WHERE rolname = '{delivery_worker_name}'; \
                       IF role_is_safe IS DISTINCT FROM TRUE THEN \
                         RAISE EXCEPTION 'unsafe session delivery worker role' \
                           USING ERRCODE = '42501'; \
                       END IF; \
                       SELECT COUNT(*) INTO compatible_creator_edges \
                         FROM pg_catalog.pg_auth_members membership \
                         JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                         WHERE membership.roleid = '{delivery_worker}'::regrole \
                           AND membership.admin_option \
                           AND NOT membership.inherit_option \
                           AND NOT membership.set_option \
                           AND grantor.rolsuper; \
                       IF compatible_creator_edges > 1 THEN \
                         RAISE EXCEPTION 'ambiguous session delivery worker creator membership' \
                           USING ERRCODE = '42501'; \
                       END IF; \
                       FOR related_role IN \
                         SELECT parent.rolname FROM pg_catalog.pg_auth_members membership \
                         JOIN pg_catalog.pg_roles parent ON parent.oid = membership.roleid \
                         WHERE membership.member = '{delivery_worker}'::regrole \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE %I FROM {delivery_worker}', related_role); \
                       END LOOP; \
                       FOR related_role IN \
                         SELECT member.rolname FROM pg_catalog.pg_auth_members membership \
                         JOIN pg_catalog.pg_roles member ON member.oid = membership.member \
                         JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                         WHERE membership.roleid = '{delivery_worker}'::regrole \
                           AND NOT (membership.admin_option \
                                    AND NOT membership.inherit_option \
                                    AND NOT membership.set_option \
                                    AND grantor.rolsuper) \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE {delivery_worker} FROM %I', related_role); \
                       END LOOP; \
                       IF EXISTS ( \
                         SELECT 1 FROM pg_catalog.pg_auth_members membership \
                         JOIN pg_catalog.pg_roles grantor ON grantor.oid = membership.grantor \
                         WHERE membership.roleid = '{delivery_worker}'::regrole \
                           AND NOT (membership.admin_option \
                                    AND NOT membership.inherit_option \
                                    AND NOT membership.set_option \
                                    AND grantor.rolsuper)) THEN \
                         RAISE EXCEPTION 'unsafe session delivery worker member role' \
                           USING ERRCODE = '42501'; \
                       END IF; \
                     END $ah_delivery_role$; \
                     ALTER ROLE {delivery_worker} LOGIN INHERIT; \
                     GRANT {worker} TO {delivery_worker} \
                       WITH ADMIN FALSE, INHERIT TRUE, SET TRUE"
                ))
                .execute(transaction.as_mut())
                .await?;

                // PostgreSQL policy expressions require schema USAGE when they
                // are parsed. The platform deliberately revoked it from the
                // migration login, so grant it transactionally via the NOLOGIN
                // owner and revoke it before commit. See PostgreSQL RLS:
                // https://www.postgresql.org/docs/current/ddl-rowsecurity.html
                sqlx::query(&format!("SET LOCAL ROLE {owner}"))
                    .execute(transaction.as_mut())
                    .await?;
                sqlx::query(&format!(
                    "GRANT USAGE ON SCHEMA {security_schema} TO SESSION_USER"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query("RESET ROLE").execute(transaction.as_mut()).await?;

                // Own the complete direct ACL, including roles left behind by
                // an older or interrupted rollout. Revoking only today's known
                // principals would make startup correctly fail on drift but
                // leave a subsequent authoritative migration unable to repair
                // it.
                sqlx::raw_sql(&format!(
                    "REVOKE ALL ON TABLE {table} FROM PUBLIC; \
                     DO $ah_delivery_acl$ \
                     DECLARE grantee_role name; \
                     BEGIN \
                       FOR grantee_role IN \
                         SELECT DISTINCT role.rolname \
                         FROM pg_catalog.pg_class relation \
                         CROSS JOIN LATERAL aclexplode(COALESCE( \
                           relation.relacl, acldefault('r', relation.relowner))) privilege \
                         JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
                         WHERE relation.oid = '{table}'::regclass \
                           AND privilege.grantee <> relation.relowner \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE ALL ON TABLE {table} FROM %I', grantee_role); \
                       END LOOP; \
                     END $ah_delivery_acl$"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query(&format!("ALTER TABLE {table} ENABLE ROW LEVEL SECURITY"))
                    .execute(transaction.as_mut())
                    .await?;
                sqlx::query(&format!("ALTER TABLE {table} FORCE ROW LEVEL SECURITY"))
                    .execute(transaction.as_mut())
                    .await?;
                // Convergence owns the complete policy set for this product
                // relation. Dropping only the expected names would leave a
                // stale permissive policy able to OR around tenant isolation.
                sqlx::query(&format!(
                    "DO $ah_delivery_policy$ \
                     DECLARE existing_policy name; \
                     BEGIN \
                       FOR existing_policy IN \
                         SELECT policy.polname FROM pg_catalog.pg_policy policy \
                         WHERE policy.polrelid = '{table}'::regclass \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'DROP POLICY %I ON {table}', existing_policy); \
                       END LOOP; \
                     END $ah_delivery_policy$"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query(&format!(
                    "CREATE POLICY ah_tenant_isolation ON {table} \
                     USING (org_id::text = {security_schema}.current_org_id()) \
                     WITH CHECK (org_id::text = {security_schema}.current_org_id())"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query(&format!(
                    "CREATE POLICY ah_maintenance_read ON {table} FOR SELECT TO {maintenance} \
                     USING (current_setting('ah.maintenance', true) = 'on')"
                ))
                .execute(transaction.as_mut())
                .await?;
                // Request traffic creates operations; the background worker
                // only claims and advances existing operations. Neither
                // principal has a runtime reason to delete journal evidence,
                // and the worker must not be able to invent operations.
                sqlx::query(&format!(
                    "CREATE POLICY ah_worker_cross_org ON {table} TO {delivery_worker} \
                     USING (true) WITH CHECK (true)"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::raw_sql(&format!(
                    "GRANT SELECT, INSERT, UPDATE ON TABLE {table} TO {request}; \
                     GRANT SELECT, UPDATE ON TABLE {table} TO {delivery_worker}"
                ))
                .execute(transaction.as_mut())
                .await?;
                sqlx::query(&format!("GRANT SELECT ON TABLE {table} TO {maintenance}"))
                    .execute(transaction.as_mut())
                    .await?;

                // A crash after acknowledgement may leave source completion
                // for the periodic worker. Product convergence owns the full
                // forced-RLS and ACL posture of these two source relations too:
                // request traffic stays tenant-scoped, maintenance stays
                // read-only and gated, and the delivery worker receives only
                // the SELECT+UPDATE needed for post-ack finalization.
                for source_table in ["session_suggestions", "feedback_requests"] {
                    let source_table = format!("{schema}.\"{source_table}\"");
                    sqlx::raw_sql(&format!(
                        "REVOKE ALL ON TABLE {source_table} FROM PUBLIC; \
                         DO $ah_delivery_source_acl$ \
                         DECLARE grantee_role name; \
                         BEGIN \
                           FOR grantee_role IN \
                             SELECT DISTINCT role.rolname \
                             FROM pg_catalog.pg_class relation \
                             CROSS JOIN LATERAL aclexplode(COALESCE( \
                               relation.relacl, acldefault('r', relation.relowner))) privilege \
                             JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
                             WHERE relation.oid = '{source_table}'::regclass \
                               AND privilege.grantee <> relation.relowner \
                           LOOP \
                             EXECUTE pg_catalog.format( \
                               'REVOKE ALL ON TABLE {source_table} FROM %I', grantee_role); \
                           END LOOP; \
                         END $ah_delivery_source_acl$"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "ALTER TABLE {source_table} ENABLE ROW LEVEL SECURITY"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "ALTER TABLE {source_table} FORCE ROW LEVEL SECURITY"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "DO $ah_delivery_source_policy$ \
                         DECLARE existing_policy name; \
                         BEGIN \
                           FOR existing_policy IN \
                             SELECT policy.polname FROM pg_catalog.pg_policy policy \
                             WHERE policy.polrelid = '{source_table}'::regclass \
                           LOOP \
                             EXECUTE pg_catalog.format( \
                               'DROP POLICY %I ON {source_table}', existing_policy); \
                           END LOOP; \
                         END $ah_delivery_source_policy$"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "CREATE POLICY ah_tenant_isolation ON {source_table} \
                         USING (org_id::text = {security_schema}.current_org_id()) \
                         WITH CHECK (org_id::text = {security_schema}.current_org_id())"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "CREATE POLICY ah_maintenance_read ON {source_table} FOR SELECT \
                         TO {maintenance} \
                         USING (current_setting('ah.maintenance', true) = 'on')"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::query(&format!(
                        "CREATE POLICY ah_session_delivery_worker ON {source_table} \
                         TO {delivery_worker} USING (true) WITH CHECK (true)"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                    sqlx::raw_sql(&format!(
                        "GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {source_table} TO {request}; \
                         GRANT SELECT, UPDATE ON TABLE {source_table} TO {delivery_worker}; \
                         GRANT SELECT ON TABLE {source_table} TO {maintenance}"
                    ))
                    .execute(transaction.as_mut())
                    .await?;
                }

                // Suggestion approval audit is part of the acknowledged
                // operation's atomic finalization. `audit_events` predates the
                // platform optional-table registry, so product convergence
                // owns its complete forced-RLS posture: signed tenant requests,
                // gated read-only maintenance, and one write-only cross-org
                // policy for the dedicated delivery login.
                let audit_table = format!("{schema}.\"audit_events\"");
                sqlx::raw_sql(&format!(
                    "REVOKE ALL ON TABLE {audit_table} FROM PUBLIC; \
                     DO $ah_delivery_audit_acl$ \
                     DECLARE grantee_role name; \
                     BEGIN \
                       FOR grantee_role IN \
                         SELECT DISTINCT role.rolname \
                         FROM pg_catalog.pg_class relation \
                         CROSS JOIN LATERAL aclexplode(COALESCE( \
                           relation.relacl, acldefault('r', relation.relowner))) privilege \
                         JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
                         WHERE relation.oid = '{audit_table}'::regclass \
                           AND privilege.grantee <> relation.relowner \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE ALL ON TABLE {audit_table} FROM %I', grantee_role); \
                       END LOOP; \
                     END $ah_delivery_audit_acl$; \
                     ALTER TABLE {audit_table} ENABLE ROW LEVEL SECURITY; \
                     ALTER TABLE {audit_table} FORCE ROW LEVEL SECURITY; \
                     DO $ah_delivery_audit_policy$ \
                     DECLARE existing_policy name; \
                     BEGIN \
                       FOR existing_policy IN \
                         SELECT policy.polname FROM pg_catalog.pg_policy policy \
                         WHERE policy.polrelid = '{audit_table}'::regclass \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'DROP POLICY %I ON {audit_table}', existing_policy); \
                       END LOOP; \
                     END $ah_delivery_audit_policy$; \
                     CREATE POLICY ah_tenant_isolation ON {audit_table} \
                       USING (org_id::text = {security_schema}.current_org_id()) \
                       WITH CHECK (org_id::text = {security_schema}.current_org_id()); \
                     CREATE POLICY ah_maintenance_read ON {audit_table} FOR SELECT \
                       TO {maintenance} \
                       USING (current_setting('ah.maintenance', true) = 'on'); \
                     CREATE POLICY ah_session_delivery_worker ON {audit_table} \
                       FOR INSERT TO {delivery_worker} WITH CHECK (true); \
                     GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {audit_table} TO {request}; \
                     GRANT SELECT ON TABLE {audit_table} TO {maintenance}; \
                     GRANT INSERT ON TABLE {audit_table} TO {delivery_worker}; \
                     DO $ah_delivery_audit_sequence$ \
                     DECLARE sequence_name text; \
                             grantee_role name; \
                     BEGIN \
                       sequence_name := pg_catalog.pg_get_serial_sequence( \
                         '{audit_table}', 'id'); \
                       IF sequence_name IS NULL THEN \
                         RAISE EXCEPTION 'audit_events.id has no owned sequence'; \
                       END IF; \
                       EXECUTE pg_catalog.format( \
                         'REVOKE ALL ON SEQUENCE %s FROM PUBLIC', sequence_name); \
                       FOR grantee_role IN \
                         SELECT DISTINCT role.rolname \
                         FROM pg_catalog.pg_class sequence \
                         CROSS JOIN LATERAL aclexplode(COALESCE( \
                           sequence.relacl, acldefault('S', sequence.relowner))) privilege \
                         JOIN pg_catalog.pg_roles role ON role.oid = privilege.grantee \
                         WHERE sequence.oid = sequence_name::regclass \
                           AND privilege.grantee <> sequence.relowner \
                       LOOP \
                         EXECUTE pg_catalog.format( \
                           'REVOKE ALL ON SEQUENCE %s FROM %I', \
                           sequence_name, grantee_role); \
                       END LOOP; \
                       EXECUTE pg_catalog.format( \
                         'GRANT USAGE, SELECT ON SEQUENCE %s TO {request}', sequence_name); \
                       EXECUTE pg_catalog.format( \
                         'GRANT USAGE ON SEQUENCE %s TO {delivery_worker}', sequence_name); \
                     END $ah_delivery_audit_sequence$"
                ))
                .execute(transaction.as_mut())
                .await?;

                sqlx::query(&format!("SET LOCAL ROLE {owner}"))
                    .execute(transaction.as_mut())
                    .await?;
                sqlx::query(&format!(
                    "REVOKE ALL ON SCHEMA {security_schema} FROM SESSION_USER"
                ))
                .execute(transaction.as_mut())
                .await?;
                Ok::<(), sqlx::Error>(())
            }
            .await;
            match result {
                Ok(()) => transaction
                    .commit()
                    .await
                    .map_err(|error| platform_migration_failure("policy_commit", error)),
                Err(error) => {
                    // This is the diagnostic the opaque error used to destroy:
                    // a product-catalog mismatch (historically `column
                    // "agentharborfs_branch_id" does not exist`) surfaces here
                    // and nowhere else.
                    let converge = platform_migration_failure("policy_convergence", error);
                    transaction
                        .rollback()
                        .await
                        .map_err(|error| platform_migration_failure("policy_rollback", error))?;
                    Err(converge)
                }
            }
        }
        .await;
        let unlock = sqlx::migrate::Migrate::unlock(&mut *connection)
            .await
            .map_err(|error| platform_migration_failure("policy_migration_unlock", error));
        match (policy_result, unlock) {
            (Ok(()), Ok(())) => Ok(()),
            _ => Err(MigrationError::PlatformMigration),
        }
    }
    .await;
    let cleanup = close_privileged_product_pool(&pool).await;
    match (operation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        _ => Err(MigrationError::PlatformMigration),
    }
}

async fn run_locked_legacy_context_transaction(
    connection: &mut sqlx::PgConnection,
    names: &PgNames,
    org_context_key: &[u8],
) -> Result<(), MigrationError> {
    // This helper owns the complete transaction lifetime. Returning on a BEGIN
    // failure therefore ends the connection borrow before the caller performs
    // the explicit session-lock release on the same backend.
    let mut transaction =
        connection.begin().await.map_err(|_| MigrationError::LegacyContextMigration)?;
    let cutover = async {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(transaction.as_mut())
            .await
            .map_err(|_| MigrationError::LegacyContextMigration)?;
        ah_local_db::authenticate_legacy_postgres_shared_catalog_in_transaction(
            &mut transaction,
            &ah_local_db::LegacySharedCatalogNames {
                data_schema: &names.schema,
                security_schema: &names.sec_schema,
                schema_owner: &names.owner,
                request: &names.request,
                worker: &names.worker,
                maintenance: &names.maintenance,
            },
        )
        .await
        .map_err(|_| MigrationError::LegacyContextMigration)?;
        ah_platform_api::schema::upgrade_legacy_signed_org_context_in_transaction(
            &mut transaction,
            names,
            org_context_key,
        )
        .await
        .map_err(|_| MigrationError::LegacyContextMigration)
    }
    .await;

    // The platform transaction contract requires immediate rollback after any
    // error. No unlock or diagnostic SQL occurs before this match completes.
    match cutover {
        Ok(()) => transaction.commit().await.map_err(|_| MigrationError::LegacyContextMigration),
        Err(error) => match transaction.rollback().await {
            Ok(()) => Err(error),
            Err(_) => Err(MigrationError::LegacyContextMigration),
        },
    }
}

async fn run_legacy_signed_context(config: &MigrationConfig) -> Result<(), MigrationError> {
    let connect_options = PgConnectOptions::from_str(&config.migration_database_url)
        .map_err(|_| MigrationError::InvalidMigrationCredential)?
        .application_name(LEGACY_CONTEXT_MIGRATION_APPLICATION_NAME)
        .disable_statement_logging();
    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(connect_options)
        .await
        .map_err(|_| MigrationError::ProductConnection)?;

    let operation = async {
        let mut connection =
            pool.acquire().await.map_err(|_| MigrationError::LegacyContextMigration)?;
        sqlx::migrate::Migrate::lock(&mut *connection)
            .await
            .map_err(|_| MigrationError::LegacyContextMigration)?;
        let names = config.platform_names.clone().unwrap_or_else(PgNames::production);
        let org_context_key = config.org_context_signer.key_bytes().to_vec();
        let transaction_result =
            run_locked_legacy_context_transaction(&mut connection, &names, &org_context_key).await;
        let unlock = sqlx::migrate::Migrate::unlock(&mut *connection)
            .await
            .map_err(|_| MigrationError::LegacyContextMigration);
        match (transaction_result, unlock) {
            (Ok(()), Ok(())) => Ok(()),
            _ => Err(MigrationError::LegacyContextMigration),
        }
    }
    .await;

    let cleanup = close_privileged_product_pool(&pool).await;
    match (operation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(())) => Err(MigrationError::LegacyContextCleanup),
        (Err(_), Err(())) => Err(MigrationError::LegacyContextMigrationAndCleanup),
    }
}

fn migration_url_with_application_name(raw: &str) -> Result<String, MigrationError> {
    let mut parsed =
        url::Url::parse(raw).map_err(|_| MigrationError::InvalidMigrationCredential)?;
    let query: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(name, _)| name != "application_name")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    parsed.set_query(None);
    parsed
        .query_pairs_mut()
        .extend_pairs(query)
        .append_pair("application_name", PLATFORM_MIGRATION_APPLICATION_NAME);
    Ok(parsed.to_string())
}

async fn run_product_migration(
    migration_database_url: &str,
    phase: MigrationPhase,
) -> Result<(), MigrationError> {
    let connect_options = PgConnectOptions::from_str(migration_database_url)
        .map_err(|_| MigrationError::InvalidMigrationCredential)?
        .application_name(PRODUCT_MIGRATION_APPLICATION_NAME)
        .disable_statement_logging();
    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(connect_options)
        .await
        .map_err(|_| MigrationError::ProductConnection)?;

    let operation = match phase {
        MigrationPhase::LegacySignedContext => unreachable!("handled before product migration"),
        MigrationPhase::SchemaOnlyExpansion => ah_local_db::expand_postgres_org_schema(&pool).await,
        MigrationPhase::FullCurrent => ah_local_db::migrate_postgres_to_current(&pool).await,
    }
    .map_err(|_| MigrationError::ProductMigration {
        phase: phase.as_str(),
    });
    let cleanup = close_privileged_product_pool(&pool).await;

    match (operation, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(())) => Err(MigrationError::ProductCleanup),
        (Err(_), Err(())) => Err(MigrationError::ProductMigrationAndCleanup {
            phase: phase.as_str(),
        }),
    }
}

/// Close the unserved, single-connection product pool and synchronize with the
/// PostgreSQL backend's exit. SQLx pool closure alone has no server-side
/// acknowledgement; PostgreSQL 16's timeout-bearing self-termination call does.
async fn close_privileged_product_pool(pool: &PgPool) -> Result<(), ()> {
    let mut connection = match pool.acquire().await {
        Ok(connection) => connection,
        Err(_) => {
            pool.close().await;
            return Err(());
        }
    };
    let close = pool.close();
    let self_termination_confirmed =
        if sqlx::query("RESET ROLE").execute(&mut *connection).await.is_ok() {
            let termination = sqlx::query_scalar::<_, bool>(
                "SELECT pg_catalog.pg_terminate_backend(pg_catalog.pg_backend_pid(), 5000)",
            )
            .fetch_one(&mut *connection)
            .await;
            matches!(
                &termination,
                Err(sqlx::Error::Database(database)) if database.code().as_deref() == Some("57P01")
            )
        } else {
            false
        };
    let _ = connection.detach().close_hard().await;
    close.await;

    if self_termination_confirmed && pool.size() == 0 {
        Ok(())
    } else {
        Err(())
    }
}

fn is_postgres_url(value: &str) -> bool {
    value.starts_with("postgres://") || value.starts_with("postgresql://")
}

const MIGRATION_ALLOWED: &[&str] = &[
    MIGRATION_DATABASE_URL_ENV,
    ORG_CONTEXT_HMAC_KEY_ENV,
    ROLLOUT_AUTHORIZATION_FILE_ENV,
    ROLLOUT_EVIDENCE_FILE_ENV,
];
const MIGRATION_REQUIRED: &[&str] = &[MIGRATION_DATABASE_URL_ENV, ORG_CONTEXT_HMAC_KEY_ENV];
const SERVING_ALLOWED: &[&str] = &[
    "AH_API_KEY",
    "AH_BILLING_API_TOKEN",
    "AH_BILLING_PROJECTION_KEY",
    "AH_BILLING_URL",
    "AH_BYO_EXECUTOR_ENABLED",
    "AH_CANONICAL_ORIGIN",
    "AH_EXECUTOR_GATEWAY_URL",
    "AH_EXECUTOR_SVID_CA_CERT_FILE",
    "AH_EXECUTOR_SVID_CA_KEY_FILE",
    "AH_EXECUTOR_TRUST_DOMAIN",
    "AH_FRONT_DOOR_ORIGIN_HOSTS",
    "AH_JWT_AUDIENCE",
    "AH_JWT_ISSUER",
    "AH_JWT_SECRET",
    "AH_MAINTENANCE_DATABASE_URL",
    "AH_ORG_CONTEXT_HMAC_KEY",
    "AH_MANAGED_EXECUTOR_ENABLED",
    "AH_MARKETING_ROOT",
    "AH_PUBLIC_BASE_URL",
    "AH_SERVING_DATABASE_URL",
    "AH_WORKER_DATABASE_URL",
    "AH_SMTP_FROM",
    "AH_SMTP_HOST",
    "AH_SMTP_IMPLICIT_TLS",
    "AH_SMTP_PASSWORD",
    "AH_SMTP_PORT",
    "AH_SMTP_USERNAME",
    "PLATFORM_BASE_URL",
    "SSO_SECRETS_KEK",
    "SSO_SECRETS_KEK_ID",
];
const SERVING_REQUIRED: &[&str] = &[
    "AH_SERVING_DATABASE_URL",
    "AH_WORKER_DATABASE_URL",
    "AH_MAINTENANCE_DATABASE_URL",
    ORG_CONTEXT_HMAC_KEY_ENV,
];
const SERVING_FORBIDDEN: &[&str] = &[
    "DATABASE_URL",
    "AH_DATABASE_URL",
    MIGRATION_DATABASE_URL_ENV,
    "MIGRATION_DATABASE_URL",
    "OWNER_DATABASE_URL",
    "PGDATABASE",
    "PGHOST",
    "PGHOSTADDR",
    "PGPASSFILE",
    "PGPASSWORD",
    "PGPORT",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGUSER",
];

/// Credential-free preflight report. It contains variable names and logical
/// source labels only; neither paths nor values are serialized.
#[derive(Debug, Serialize, Eq, PartialEq)]
pub struct CredentialPreflightReport {
    pub schema: &'static str,
    pub status: &'static str,
    pub sources: Vec<CredentialSourceReport>,
}

/// One logical environment source in a preflight report.
#[derive(Debug, Serialize, Eq, PartialEq)]
pub struct CredentialSourceReport {
    pub plane: &'static str,
    pub allowed_variables: Vec<&'static str>,
    pub observed_variables: Vec<String>,
}

/// Sanitized preflight failures. Messages identify variable names and logical
/// planes, never environment values or filesystem paths.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum PreflightError {
    #[error("migration and serving environment files resolve to the same file")]
    AliasedFiles,
    #[error("{plane} environment file could not be read")]
    UnreadableFile { plane: &'static str },
    #[error("{plane} environment file has invalid syntax at line {line}")]
    InvalidSyntax { plane: &'static str, line: usize },
    #[error("{plane} environment is missing required variable {variable}")]
    MissingVariable {
        plane: &'static str,
        variable: &'static str,
    },
    #[error("{plane} environment contains forbidden or unknown variable {variable}")]
    ForbiddenVariable {
        plane: &'static str,
        variable: String,
    },
}

/// Validate disjoint migration and serving environment files and return a
/// value-free, deterministic allowlist/provenance report.
pub fn preflight_credential_files(
    migration_file: &Path,
    serving_file: &Path,
) -> Result<CredentialPreflightReport, PreflightError> {
    let migration_canonical = std::fs::canonicalize(migration_file)
        .map_err(|_| PreflightError::UnreadableFile { plane: "migration" })?;
    let serving_canonical = std::fs::canonicalize(serving_file)
        .map_err(|_| PreflightError::UnreadableFile { plane: "serving" })?;
    if files_alias(&migration_canonical, &serving_canonical) {
        return Err(PreflightError::AliasedFiles);
    }

    let migration = environment_variable_names(migration_file, "migration")?;
    let serving = environment_variable_names(serving_file, "serving")?;
    validate_variables(
        "migration",
        &migration,
        MIGRATION_ALLOWED,
        MIGRATION_REQUIRED,
    )?;
    for forbidden in SERVING_FORBIDDEN {
        if serving.contains(*forbidden) {
            return Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: (*forbidden).to_string(),
            });
        }
    }
    for variable in &serving {
        if variable.ends_with("DATABASE_URL") && !SERVING_REQUIRED.contains(&variable.as_str()) {
            return Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: variable.clone(),
            });
        }
    }
    validate_variables("serving", &serving, SERVING_ALLOWED, SERVING_REQUIRED)?;

    Ok(CredentialPreflightReport {
        schema: "agent-harbor.credential-preflight.v1",
        status: "pass",
        sources: vec![
            CredentialSourceReport {
                plane: "migration",
                allowed_variables: MIGRATION_ALLOWED.to_vec(),
                observed_variables: migration.into_iter().collect(),
            },
            CredentialSourceReport {
                plane: "serving",
                allowed_variables: SERVING_ALLOWED.to_vec(),
                observed_variables: serving.into_iter().collect(),
            },
        ],
    })
}

fn files_alias(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        if let (Ok(first), Ok(second)) = (std::fs::metadata(first), std::fs::metadata(second)) {
            return first.dev() == second.dev() && first.ino() == second.ino();
        }
    }
    false
}

fn validate_variables(
    plane: &'static str,
    observed: &BTreeSet<String>,
    allowed: &[&'static str],
    required: &[&'static str],
) -> Result<(), PreflightError> {
    for variable in observed {
        if !allowed.contains(&variable.as_str()) {
            return Err(PreflightError::ForbiddenVariable {
                plane,
                variable: variable.clone(),
            });
        }
    }
    for required_variable in required {
        if !observed.contains(*required_variable) {
            return Err(PreflightError::MissingVariable {
                plane,
                variable: required_variable,
            });
        }
    }
    Ok(())
}

fn environment_variable_names(
    path: &Path,
    plane: &'static str,
) -> Result<BTreeSet<String>, PreflightError> {
    let contents =
        std::fs::read_to_string(path).map_err(|_| PreflightError::UnreadableFile { plane })?;
    let mut variables = BTreeSet::new();
    for (index, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, _) = line.split_once('=').ok_or(PreflightError::InvalidSyntax {
            plane,
            line: index + 1,
        })?;
        let name = name.trim();
        let valid = !name.is_empty()
            && name.bytes().enumerate().all(|(position, byte)| {
                byte == b'_' || byte.is_ascii_uppercase() || (position > 0 && byte.is_ascii_digit())
            });
        if !valid {
            return Err(PreflightError::InvalidSyntax {
                plane,
                line: index + 1,
            });
        }
        variables.insert(name.to_string());
    }
    Ok(variables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::Write as _;

    const TEST_ORG_CONTEXT_KEY_HEX: &str =
        "abababababababababababababababababababababababababababababababab";

    struct TestLog {
        path: std::path::PathBuf,
        file: File,
        passed: bool,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join("ah-migrate-test-logs");
            std::fs::create_dir_all(&directory).expect("create test log directory");
            let path = directory.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique test log");
            Self {
                path,
                file,
                passed: false,
            }
        }

        fn record(&mut self, message: &str) {
            writeln!(self.file, "{message}").expect("write test log");
        }

        fn pass(mut self) {
            self.passed = true;
            self.file.flush().expect("flush test log");
        }
    }

    #[allow(clippy::disallowed_methods)]
    impl Drop for TestLog {
        fn drop(&mut self) {
            if !self.passed && std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", self.path.display());
            }
        }
    }

    /// A `tracing` writer that accumulates rendered events in memory so a test
    /// can assert on what the migrator actually logged.
    #[derive(Clone)]
    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured log mutex").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
        type Writer = Self;

        fn make_writer(&self) -> Self::Writer {
            self.clone()
        }
    }

    /// Render `emit`'s `tracing` output to a string.
    fn captured_tracing<T>(emit: impl FnOnce() -> T) -> (T, String) {
        let buffer = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(CapturedLog(std::sync::Arc::clone(&buffer)))
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .finish();
        let value = tracing::subscriber::with_default(subscriber, emit);
        let rendered = String::from_utf8(buffer.lock().expect("captured log mutex").clone())
            .expect("captured log is UTF-8");
        (value, rendered)
    }

    /// Regression for the diagnostic gap that turned one migration bug into
    /// eleven identical `PlatformMigration` failures: the cause must reach the
    /// log, and must NOT reach the returned error.
    ///
    /// Both directions matter. Logging nothing destroys the diagnostic (the real
    /// incident was a one-line `column "agentharborfs_branch_id" does not
    /// exist`); returning the cause would put a credential-bearing DSN into
    /// operator-visible output, which `MigrationError`'s doc comment forbids.
    #[test]
    fn platform_migration_failures_are_logged_and_still_returned_redacted() {
        let mut log = TestLog::new("platform_migration_failures_are_logged");
        let cause = "error returned from database: column \
                     \"agentharborfs_branch_id\" does not exist";
        let (returned, rendered) =
            captured_tracing(|| platform_migration_failure("policy_convergence", cause));
        log.record(&rendered);

        assert_eq!(
            returned,
            MigrationError::PlatformMigration,
            "the returned error must stay the redacted platform-migration variant"
        );
        assert!(
            rendered.contains("policy_convergence"),
            "the log must name WHICH phase failed so the three phases stop \
             sharing one label; rendered={rendered}"
        );
        assert!(
            rendered.contains("agentharborfs_branch_id"),
            "the log must carry the recoverable cause; rendered={rendered}"
        );
        assert!(
            rendered.contains("ah-migrate"),
            "the log must carry the `component` field the logging guidelines \
             prescribe; rendered={rendered}"
        );

        // The returned error is what operator-facing output prints. It must
        // reveal nothing beyond the variant's own static message.
        let displayed = returned.to_string();
        assert!(
            !displayed.contains("agentharborfs_branch_id") && !displayed.contains("column"),
            "the returned error must not carry the cause: {displayed}"
        );

        // A structural precondition has no error value, only a constant detail.
        let (violation, rendered) = captured_tracing(|| {
            platform_migration_violation("policy_relation_probe", "detail-under-test")
        });
        log.record(&rendered);
        assert_eq!(violation, MigrationError::PlatformMigration);
        assert!(
            rendered.contains("policy_relation_probe") && rendered.contains("detail-under-test"),
            "a precondition violation must log its phase and detail; rendered={rendered}"
        );
        assert!(
            !violation.to_string().contains("detail-under-test"),
            "a precondition violation must not leak its detail into the returned error"
        );
        log.pass();
    }

    fn env_file(directory: &tempfile::TempDir, name: &str, contents: &str) -> std::path::PathBuf {
        let path = directory.path().join(name);
        let mut file = std::fs::File::create(&path).expect("create env fixture");
        file.write_all(contents.as_bytes()).expect("write env fixture");
        path
    }

    #[test]
    fn credential_preflight_reports_names_without_values() {
        let mut log = TestLog::new("credential_preflight_reports_names_without_values");
        log.record("constructing disjoint migration and serving environment fixtures");
        let directory = tempfile::tempdir().expect("tempdir");
        let secret = "credential-value-that-must-never-appear";
        let migration = env_file(
            &directory,
            "migration.env",
            &format!(
                "{MIGRATION_DATABASE_URL_ENV}=postgresql://owner:{secret}@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n"
            ),
        );
        let serving = env_file(
            &directory,
            "serving.env",
            &format!(
                "AH_SERVING_DATABASE_URL=postgresql://request:{secret}@db/app\n\
                 AH_WORKER_DATABASE_URL=postgresql://worker:{secret}@db/app\n\
                 AH_MAINTENANCE_DATABASE_URL=postgresql://jit:{secret}@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n\
                 AH_JWT_SECRET={secret}\n"
            ),
        );

        let report = preflight_credential_files(&migration, &serving).expect("preflight");
        let rendered = serde_json::to_string(&report).expect("serialize report");
        assert!(!rendered.contains(secret));
        assert!(rendered.contains(MIGRATION_DATABASE_URL_ENV));
        assert!(rendered.contains("AH_SERVING_DATABASE_URL"));
        assert!(rendered.contains("AH_WORKER_DATABASE_URL"));
        assert!(rendered.contains("AH_MAINTENANCE_DATABASE_URL"));
        assert!(rendered.contains(ORG_CONTEXT_HMAC_KEY_ENV));
        log.record("value-free report contained only expected variable names");
        log.pass();
    }

    #[test]
    fn credential_preflight_rejects_aliases_and_owner_visibility() {
        let mut log = TestLog::new("credential_preflight_rejects_aliases_and_owner_visibility");
        log.record("checking identical path and owner variable refusal");
        let directory = tempfile::tempdir().expect("tempdir");
        let migration = env_file(
            &directory,
            "migration.env",
            &format!(
                "{MIGRATION_DATABASE_URL_ENV}=postgresql://owner@db/app\n\
                 {ORG_CONTEXT_HMAC_KEY_ENV}={TEST_ORG_CONTEXT_KEY_HEX}\n"
            ),
        );
        assert_eq!(
            preflight_credential_files(&migration, &migration),
            Err(PreflightError::AliasedFiles)
        );

        let serving = env_file(
            &directory,
            "serving.env",
            "AH_SERVING_DATABASE_URL=postgresql://request@db/app\n\
             AH_WORKER_DATABASE_URL=postgresql://worker@db/app\n\
             AH_MAINTENANCE_DATABASE_URL=postgresql://jit@db/app\n\
             AH_ORG_CONTEXT_HMAC_KEY=abababababababababababababababababababababababababababababababab\n\
             DATABASE_URL=postgresql://owner@db/app\n",
        );
        assert_eq!(
            preflight_credential_files(&migration, &serving),
            Err(PreflightError::ForbiddenVariable {
                plane: "serving",
                variable: "DATABASE_URL".to_string(),
            })
        );
        log.record("aliases and serving owner visibility were rejected");
        log.pass();
    }

    #[cfg(unix)]
    #[test]
    fn credential_preflight_rejects_symlink_and_hardlink_aliases() {
        use std::os::unix::fs::symlink;

        let mut log = TestLog::new("credential_preflight_rejects_symlink_and_hardlink_aliases");
        log.record("checking symlink and same-inode hardlink aliases");
        let directory = tempfile::tempdir().expect("tempdir");
        let migration = env_file(
            &directory,
            "migration.env",
            &format!("{MIGRATION_DATABASE_URL_ENV}=postgresql://owner@db/app\n"),
        );
        let symlink_path = directory.path().join("serving-symlink.env");
        symlink(&migration, &symlink_path).expect("create symlink alias");
        assert_eq!(
            preflight_credential_files(&migration, &symlink_path),
            Err(PreflightError::AliasedFiles)
        );

        let hardlink_path = directory.path().join("serving-hardlink.env");
        std::fs::hard_link(&migration, &hardlink_path).expect("create hardlink alias");
        assert_eq!(
            preflight_credential_files(&migration, &hardlink_path),
            Err(PreflightError::AliasedFiles)
        );
        log.record("both filesystem alias forms were rejected");
        log.pass();
    }

    #[test]
    fn migration_phase_has_no_ambiguous_default() {
        let mut log = TestLog::new("migration_phase_has_no_ambiguous_default");
        log.record("checking the complete explicit phase spelling set");
        assert_eq!(
            "schema-only-expansion".parse(),
            Ok(MigrationPhase::SchemaOnlyExpansion)
        );
        assert_eq!("full-current".parse(), Ok(MigrationPhase::FullCurrent));
        assert_eq!(
            "".parse::<MigrationPhase>(),
            Err(MigrationError::InvalidPhase)
        );
        log.record("missing phase was rejected");
        log.pass();
    }

    #[test]
    fn migration_config_requires_exact_redacted_org_context_key() {
        let log = TestLog::new("migration_config_requires_exact_redacted_org_context_key");
        let lookup = |key: &str| match key {
            MIGRATION_DATABASE_URL_ENV => Some("postgresql://owner@db/app".to_string()),
            ORG_CONTEXT_HMAC_KEY_ENV => Some(TEST_ORG_CONTEXT_KEY_HEX.to_string()),
            _ => None,
        };
        let config = MigrationConfig::from_lookup(MigrationPhase::FullCurrent, lookup)
            .expect("exact 32-byte signer accepted");
        let signer_debug = format!("{:?}", config.org_context_signer);
        assert!(signer_debug.contains("[REDACTED]"));
        assert!(!signer_debug.contains(TEST_ORG_CONTEXT_KEY_HEX));

        let missing = match MigrationConfig::from_lookup(MigrationPhase::FullCurrent, |key| {
            (key == MIGRATION_DATABASE_URL_ENV).then(|| "postgresql://owner@db/app".to_string())
        }) {
            Ok(_) => panic!("missing signer must fail closed"),
            Err(error) => error,
        };
        assert_eq!(missing, MigrationError::MissingOrgContextKey);

        let invalid =
            match MigrationConfig::from_lookup(MigrationPhase::FullCurrent, |key| match key {
                MIGRATION_DATABASE_URL_ENV => Some("postgresql://owner@db/app".to_string()),
                ORG_CONTEXT_HMAC_KEY_ENV => Some("too-short".to_string()),
                _ => None,
            }) {
                Ok(_) => panic!("wrong-length signer must fail closed"),
                Err(error) => error,
            };
        assert_eq!(invalid, MigrationError::InvalidOrgContextKey);
        log.pass();
    }

    #[test]
    fn platform_migration_application_name_is_canonical_and_preserves_other_parameters() {
        let mut log = TestLog::new(
            "platform_migration_application_name_is_canonical_and_preserves_other_parameters",
        );
        let rewritten = migration_url_with_application_name(
            "postgresql://owner:secret@db.example/app?sslmode=require&application_name=caller&target_session_attrs=read-write",
        )
        .expect("rewrite valid PostgreSQL URL");
        let parsed = url::Url::parse(&rewritten).expect("parse rewritten URL");
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        assert!(pairs.contains(&("sslmode".to_string(), "require".to_string())));
        assert!(pairs.contains(&("target_session_attrs".to_string(), "read-write".to_string(),)));
        let application_names: Vec<&str> = pairs
            .iter()
            .filter_map(|(name, value)| (name == "application_name").then_some(value.as_str()))
            .collect();
        assert_eq!(
            application_names,
            vec![PLATFORM_MIGRATION_APPLICATION_NAME],
            "caller application_name must be replaced, never duplicated or retained"
        );
        log.record("canonical platform identity replaced caller value and preserved other query parameters");
        log.pass();
    }
}
