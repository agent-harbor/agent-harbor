// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AgentHarborFS branch-column rename crosses a schema-only hosted rollout.
//!
//! A pre-rebrand SQLx binary must still see its old migration manifest and
//! `agentfs_branch_id`, while a current serving binary must be able to read and
//! write `agentharborfs_branch_id`. The schema-only phase therefore keeps both
//! columns synchronized without recording a newer migration. The full-current
//! phase contracts this exact compatibility shape before the immutable rename
//! migration runs; that migration then observes only the canonical column.

use sqlx::{Connection, Executor, PgConnection};

const LEGACY: &str = "agentfs_branch_id";
const CANONICAL: &str = "agentharborfs_branch_id";
const FUNCTION: &str = "ah_session_branch_compat_fn";
const TRIGGER: &str = "ah_session_branch_compat";

/// One `pg_proc` row reduced to the exact posture the sync routine must have:
/// `(prosrc, prosecdef, proleakproof, provolatile, owned_by_current_user,
/// takes_no_arguments, returns_trigger, is_unconfigured_plpgsql)`.
///
/// The catalog is inspected positionally rather than by name because the audit
/// must be exact: every attribute that could change the routine's behavior is
/// compared, so a named struct would add no safety and the shape is matched in
/// exactly one place.
type SessionBranchRoutinePosture = (String, bool, bool, String, bool, bool, bool, bool);

/// One `pg_trigger` row reduced to the exact posture the sync trigger must have:
/// `(tgtype, tgenabled, has_no_when_clause, takes_no_arguments,
/// has_no_column_list, is_not_internal, is_not_constraint_or_deferred,
/// points_at_the_audited_routine)`.
type SessionBranchTriggerPosture = (i16, String, bool, bool, bool, bool, bool, bool);

// `pg_proc.prosrc` retains this body verbatim. Comparing it on every retry
// refuses a changed trigger rather than silently replacing one that could
// corrupt branch ownership before the old replicas have retired.
const SYNC_BODY: &str = r#"
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.agentfs_branch_id IS NOT NULL
           AND NEW.agentharborfs_branch_id IS NOT NULL
           AND NEW.agentfs_branch_id IS DISTINCT FROM NEW.agentharborfs_branch_id THEN
            RAISE EXCEPTION 'conflicting session branch identities'
                USING ERRCODE = '23514';
        END IF;
        NEW.agentfs_branch_id := COALESCE(NEW.agentfs_branch_id, NEW.agentharborfs_branch_id);
        NEW.agentharborfs_branch_id := NEW.agentfs_branch_id;
    ELSIF NEW.agentfs_branch_id IS DISTINCT FROM OLD.agentfs_branch_id
          AND NEW.agentharborfs_branch_id IS DISTINCT FROM OLD.agentharborfs_branch_id THEN
        IF NEW.agentfs_branch_id IS DISTINCT FROM NEW.agentharborfs_branch_id THEN
            RAISE EXCEPTION 'conflicting session branch updates'
                USING ERRCODE = '23514';
        END IF;
    ELSIF NEW.agentfs_branch_id IS DISTINCT FROM OLD.agentfs_branch_id THEN
        NEW.agentharborfs_branch_id := NEW.agentfs_branch_id;
    ELSIF NEW.agentharborfs_branch_id IS DISTINCT FROM OLD.agentharborfs_branch_id THEN
        NEW.agentfs_branch_id := NEW.agentharborfs_branch_id;
    ELSIF NEW.agentfs_branch_id IS DISTINCT FROM NEW.agentharborfs_branch_id THEN
        RAISE EXCEPTION 'divergent stored session branch identities'
            USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
"#;

fn refusal(message: impl Into<String>) -> crate::Error {
    crate::Error::migration(format!(
        "PostgreSQL session branch compatibility refused the database: {}",
        message.into()
    ))
}

fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

async fn product_schema(connection: &mut PgConnection) -> crate::Result<String> {
    sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(connection)
        .await
        .map_err(|error| refusal(format!("cannot resolve product schema: {error}")))
}

async fn column_state(connection: &mut PgConnection, schema: &str) -> crate::Result<(bool, bool)> {
    let columns: Vec<(String, String, bool, bool, bool)> = sqlx::query_as(
        "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
                a.attnotnull, a.attgenerated <> '', d.oid IS NOT NULL \
         FROM pg_attribute a \
         JOIN pg_class c ON c.oid = a.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         WHERE n.nspname = $1 AND c.relname = 'sessions' AND c.relkind = 'r' \
           AND a.attnum > 0 AND NOT a.attisdropped \
           AND a.attname IN ($2, $3) ORDER BY a.attname",
    )
    .bind(schema)
    .bind(LEGACY)
    .bind(CANONICAL)
    .fetch_all(connection)
    .await
    .map_err(|error| refusal(format!("cannot inspect session branch columns: {error}")))?;
    for (_, data_type, not_null, generated, defaulted) in &columns {
        if data_type != "text" || *not_null || *generated || *defaulted {
            return Err(refusal("session branch column has an unsafe shape"));
        }
    }
    Ok((
        columns.iter().any(|(name, ..)| name == LEGACY),
        columns.iter().any(|(name, ..)| name == CANONICAL),
    ))
}

async fn compatibility_artifacts_are_exact(
    connection: &mut PgConnection,
    schema: &str,
    require_present: bool,
) -> crate::Result<()> {
    let routine: Option<SessionBranchRoutinePosture> = sqlx::query_as(
        "SELECT p.prosrc, p.prosecdef, p.proleakproof, p.provolatile::text, \
                p.proowner = current_user::regrole::oid, p.pronargs = 0, \
                p.prorettype = 'pg_catalog.trigger'::regtype, \
                l.lanname = 'plpgsql' AND p.proconfig IS NULL \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         JOIN pg_language l ON l.oid = p.prolang \
         WHERE n.nspname = $1 AND p.proname = $2",
    )
    .bind(schema)
    .bind(FUNCTION)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| refusal(format!("cannot inspect session branch routine: {error}")))?;
    let trigger: Option<SessionBranchTriggerPosture> = sqlx::query_as(
        "SELECT t.tgtype, t.tgenabled::text, t.tgqual IS NULL, t.tgnargs = 0, \
                t.tgattr = ''::int2vector, NOT t.tgisinternal, \
                t.tgconstraint = 0 AND NOT t.tgdeferrable AND NOT t.tginitdeferred, \
                t.tgfoid = to_regprocedure(format('%I.%I()', $1, $3)) \
         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = $1 AND c.relname = 'sessions' AND t.tgname = $2",
    )
    .bind(schema)
    .bind(TRIGGER)
    .bind(FUNCTION)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| refusal(format!("cannot inspect session branch trigger: {error}")))?;
    if require_present {
        if !matches!(routine, Some((ref body, false, false, ref volatility, true, true, true, true))
                     if body == SYNC_BODY && volatility == "v")
            || !matches!(trigger, Some((23, ref enabled, true, true, true, true, true, true))
                         if enabled == "O")
        {
            return Err(refusal(
                "session branch synchronization artifacts are not exact",
            ));
        }
    } else if routine.is_some() || trigger.is_some() {
        return Err(refusal(
            "unexpected session branch synchronization artifacts",
        ));
    }
    Ok(())
}

async fn values_are_equal(connection: &mut PgConnection, schema: &str) -> crate::Result<()> {
    let divergent: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM {}.\"sessions\" \
         WHERE \"{LEGACY}\" IS DISTINCT FROM \"{CANONICAL}\")",
        quote_ident(schema)
    ))
    .fetch_one(connection)
    .await
    .map_err(|error| refusal(format!("cannot verify session branch values: {error}")))?;
    if divergent {
        return Err(refusal(
            "session branch columns contain divergent identities",
        ));
    }
    Ok(())
}

/// Refuse a hostile branch projection before the full-current path records
/// tenant/org rename metadata or repairs migration checksums. This is only a
/// preflight; contraction repeats the check while holding an exclusive table
/// lock so a concurrent writer cannot invalidate the authenticated values.
pub(crate) async fn authenticate_before_current(
    connection: &mut PgConnection,
) -> crate::Result<()> {
    let schema = product_schema(connection).await?;
    let (legacy, canonical) = column_state(connection, &schema).await?;
    if legacy && canonical {
        compatibility_artifacts_are_exact(connection, &schema, true).await?;
        values_are_equal(connection, &schema).await
    } else {
        compatibility_artifacts_are_exact(connection, &schema, false).await
    }
}

/// Called inside the tenant/org expansion transaction, with `sessions` locked.
pub(crate) async fn prepare_schema_only(connection: &mut PgConnection) -> crate::Result<()> {
    let schema = product_schema(connection).await?;
    let (legacy, canonical) = column_state(connection, &schema).await?;
    if !legacy {
        if canonical {
            compatibility_artifacts_are_exact(connection, &schema, false).await?;
            return Ok(());
        }
        return Err(refusal("sessions has neither branch identity column"));
    }
    if canonical {
        compatibility_artifacts_are_exact(connection, &schema, true).await?;
        return values_are_equal(connection, &schema).await;
    }
    compatibility_artifacts_are_exact(connection, &schema, false).await?;
    let table = format!("{}.\"sessions\"", quote_ident(&schema));
    let routine = format!("{}.{}", quote_ident(&schema), quote_ident(FUNCTION));
    connection
        .execute(format!("ALTER TABLE {table} ADD COLUMN \"{CANONICAL}\" TEXT").as_str())
        .await
        .map_err(|error| refusal(format!("cannot add canonical branch column: {error}")))?;
    connection
        .execute(
            format!(
                "UPDATE {table} SET \"{CANONICAL}\" = \"{LEGACY}\" \
                 WHERE \"{LEGACY}\" IS NOT NULL"
            )
            .as_str(),
        )
        .await
        .map_err(|error| refusal(format!("cannot copy session branch identities: {error}")))?;
    connection
        .execute(
            format!(
                "CREATE FUNCTION {routine}() RETURNS trigger LANGUAGE plpgsql \
                 SECURITY INVOKER AS $ah_branch${SYNC_BODY}$ah_branch$"
            )
            .as_str(),
        )
        .await
        .map_err(|error| refusal(format!("cannot create branch synchronization: {error}")))?;
    connection
        .execute(
            format!(
                "CREATE TRIGGER {TRIGGER} BEFORE INSERT OR UPDATE ON {table} \
                 FOR EACH ROW EXECUTE FUNCTION {routine}()"
            )
            .as_str(),
        )
        .await
        .map_err(|error| refusal(format!("cannot install branch synchronization: {error}")))?;
    compatibility_artifacts_are_exact(connection, &schema, true).await?;
    values_are_equal(connection, &schema).await
}

/// Remove only the authenticated dual-column layer before the immutable
/// `20260914000001` SQLx migration. No old binary may restart after this phase.
pub(crate) async fn contract_before_current(connection: &mut PgConnection) -> crate::Result<()> {
    let schema = product_schema(connection).await?;
    let (legacy, canonical) = column_state(connection, &schema).await?;
    if !legacy && !canonical {
        // Fresh/platform-first databases have not installed product sessions.
        compatibility_artifacts_are_exact(connection, &schema, false).await?;
        return Ok(());
    }
    if !(legacy && canonical) {
        compatibility_artifacts_are_exact(connection, &schema, false).await?;
        return Ok(());
    }
    let mut transaction = connection
        .begin()
        .await
        .map_err(|error| refusal(format!("cannot begin session branch contraction: {error}")))?;
    let table = format!("{}.\"sessions\"", quote_ident(&schema));
    let routine = format!("{}.{}", quote_ident(&schema), quote_ident(FUNCTION));
    transaction
        .execute(format!("LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE").as_str())
        .await
        .map_err(|error| refusal(format!("cannot lock session branch contraction: {error}")))?;
    compatibility_artifacts_are_exact(&mut transaction, &schema, true).await?;
    values_are_equal(&mut transaction, &schema).await?;
    transaction
        .execute(format!("DROP TRIGGER {TRIGGER} ON {table}").as_str())
        .await
        .map_err(|error| refusal(format!("cannot remove branch trigger: {error}")))?;
    transaction
        .execute(format!("DROP FUNCTION {routine}()").as_str())
        .await
        .map_err(|error| refusal(format!("cannot remove branch routine: {error}")))?;
    transaction
        .execute(format!("ALTER TABLE {table} DROP COLUMN \"{LEGACY}\"").as_str())
        .await
        .map_err(|error| refusal(format!("cannot retire legacy branch column: {error}")))?;
    transaction
        .commit()
        .await
        .map_err(|error| refusal(format!("cannot commit session branch contraction: {error}")))
}
