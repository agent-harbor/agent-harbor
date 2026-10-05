// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hosted posture of the vault-sync relations
//! (`specs/Platform-Login-and-Credential-Sync.md`, "Hosted vault storage";
//! `specs/Hosted-Tenant-Isolation.md`, registry).
//!
//! The product genesis creates the vault relations and the platform's
//! `ah-vault-sync` is their only hosted accessor. Migration
//! `20261004000001_vault_storage_split` split them by owner kind:
//!
//! * the **personal** relations (`user_vault_*`) are keyed by `user_id` alone.
//!   Hosted, they carry the forced user floor: ENABLE + FORCE row-level
//!   security, the PUBLIC `ah_user_isolation` policy
//!   (`user_id = current_user_id()`, the platform's `ScopeKind::User`
//!   predicate) and the gated maintenance read;
//! * the **organization** relations (`vault_*`) carry a non-null `org_id` and
//!   the forced tenant floor (`ah_tenant_isolation`). Their rows also belong to
//!   one user, so RESTRICTIVE owner policies scoped to the request role require
//!   the signed user to own every device and object it touches and every
//!   directory entry it writes. The directory stays readable by the whole
//!   organization, which the membership chain requires.
//!
//! This one list is shared by the two product components that must agree on
//! it: `ah-migrate` converges exactly this posture, and the real-hosted
//! `ah-rest-server` boot refuses to start when the catalog drifts from it. No
//! worker principal holds anything on these relations: nothing outside a
//! request reads or writes the vault.

/// The owner kind of a vault relation, and so its isolation policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedVaultScope {
    /// Keyed by `user_id` alone: the forced user floor.
    User,
    /// Keyed by a non-null `org_id`: the forced tenant floor, plus the
    /// request role's owner policies.
    Org,
}

/// A command a RESTRICTIVE owner policy applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedVaultOwnerCommand {
    /// Every command: the row is visible to, and writable by, its owner only.
    All,
    /// INSERT: a new row must name the signed user as its owner.
    Insert,
    /// UPDATE: only the signed user's rows change, and stay theirs.
    Update,
}

impl HostedVaultOwnerCommand {
    /// The `FOR` clause of `CREATE POLICY`.
    pub const fn sql(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
        }
    }

    /// `pg_policy.polcmd` for this command.
    pub const fn polcmd(self) -> char {
        match self {
            Self::All => '*',
            Self::Insert => 'a',
            Self::Update => 'w',
        }
    }

    /// Whether the policy carries a `USING` clause (INSERT has none).
    pub const fn has_using(self) -> bool {
        !matches!(self, Self::Insert)
    }
}

/// The exact hosted posture of one vault relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostedVaultRelation {
    /// Unqualified relation name in the product schema.
    pub table: &'static str,
    /// Its owner kind.
    pub scope: HostedVaultScope,
    /// The request role's table privileges, as written in `GRANT`.
    pub request_privileges: &'static str,
    /// The columns the request role may UPDATE (a column-level grant), empty
    /// when the relation is never updated.
    pub request_update_columns: &'static [&'static str],
    /// The RESTRICTIVE owner policies scoped to the request role, by name.
    /// Empty for the personal relations, whose PUBLIC policy is already the
    /// owner predicate.
    pub owner_policies: &'static [(&'static str, HostedVaultOwnerCommand)],
}

/// The PUBLIC isolation policy of a personal vault relation. The name is the
/// platform's for `ScopeKind::User`.
pub const HOSTED_VAULT_USER_POLICY: &str = "ah_user_isolation";

/// The owner predicate shared by the personal relations' PUBLIC policy and
/// the organization relations' RESTRICTIVE owner policies, against
/// `security_schema` (already quoted).
pub fn hosted_vault_owner_predicate(security_schema: &str) -> String {
    format!("user_id = {security_schema}.current_user_id()")
}

/// Columns a published directory entry's re-publish rewrites.
const MEMBER_UPDATE_COLUMNS: &[&str] = &[
    "x25519_public",
    "ed25519_public",
    "is_refresher",
    "updated_at",
];

/// Columns an object replacement rewrites.
const OBJECT_UPDATE_COLUMNS: &[&str] = &["version", "ciphertext", "updated_at"];

/// The six vault relations and the exact request authority each needs.
///
/// * devices: enrollment checks for a duplicate (SELECT) and stores the
///   device (INSERT); the listing reads (SELECT). Nothing updates or deletes a
///   device (there is no revocation endpoint), so there is no UPDATE or
///   DELETE.
/// * objects: a PUT reads the stored version (SELECT), creates the object
///   (INSERT) or replaces its version, ciphertext and timestamp (UPDATE of
///   those columns only, so an object can never be moved to another user,
///   organization or id); GET and the listing read. Nothing deletes one.
/// * directory: a publish rewrites the caller's entry's keys, flag and
///   timestamp (UPDATE of those columns) or inserts it; the listing and the
///   advisory ACL read. Nothing deletes one.
///
/// TRUNCATE, REFERENCES and TRIGGER are never granted.
pub const HOSTED_VAULT_RELATIONS: [HostedVaultRelation; 6] = [
    HostedVaultRelation {
        table: "user_vault_devices",
        scope: HostedVaultScope::User,
        request_privileges: "SELECT, INSERT",
        request_update_columns: &[],
        owner_policies: &[],
    },
    HostedVaultRelation {
        table: "user_vault_objects",
        scope: HostedVaultScope::User,
        request_privileges: "SELECT, INSERT",
        request_update_columns: OBJECT_UPDATE_COLUMNS,
        owner_policies: &[],
    },
    HostedVaultRelation {
        table: "user_vault_team_members",
        scope: HostedVaultScope::User,
        request_privileges: "SELECT, INSERT",
        request_update_columns: MEMBER_UPDATE_COLUMNS,
        owner_policies: &[],
    },
    HostedVaultRelation {
        table: "vault_devices",
        scope: HostedVaultScope::Org,
        request_privileges: "SELECT, INSERT",
        request_update_columns: &[],
        owner_policies: &[("ah_vault_owner", HostedVaultOwnerCommand::All)],
    },
    HostedVaultRelation {
        table: "vault_objects",
        scope: HostedVaultScope::Org,
        request_privileges: "SELECT, INSERT",
        request_update_columns: OBJECT_UPDATE_COLUMNS,
        owner_policies: &[("ah_vault_owner", HostedVaultOwnerCommand::All)],
    },
    HostedVaultRelation {
        table: "vault_team_members",
        scope: HostedVaultScope::Org,
        request_privileges: "SELECT, INSERT",
        request_update_columns: MEMBER_UPDATE_COLUMNS,
        owner_policies: &[
            ("ah_vault_owner_insert", HostedVaultOwnerCommand::Insert),
            ("ah_vault_owner_update", HostedVaultOwnerCommand::Update),
        ],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The list is the single source of both the convergence and the boot
    /// check, so its shape is pinned: three personal and three organization
    /// relations, no DELETE/TRUNCATE anywhere, owner policies only on the
    /// organization relations, and every organization relation's writes owned.
    #[test]
    fn hosted_vault_relations_are_least_privilege_and_split_by_owner_kind() {
        let personal: Vec<&str> = HOSTED_VAULT_RELATIONS
            .iter()
            .filter(|relation| relation.scope == HostedVaultScope::User)
            .map(|relation| relation.table)
            .collect();
        let org: Vec<&str> = HOSTED_VAULT_RELATIONS
            .iter()
            .filter(|relation| relation.scope == HostedVaultScope::Org)
            .map(|relation| relation.table)
            .collect();
        assert_eq!(
            personal,
            [
                "user_vault_devices",
                "user_vault_objects",
                "user_vault_team_members"
            ]
        );
        assert_eq!(
            org,
            ["vault_devices", "vault_objects", "vault_team_members"]
        );
        for relation in HOSTED_VAULT_RELATIONS {
            for privilege in relation.request_privileges.split(", ") {
                assert!(
                    matches!(privilege, "SELECT" | "INSERT"),
                    "{} grants {privilege}",
                    relation.table
                );
            }
            match relation.scope {
                HostedVaultScope::User => assert!(relation.owner_policies.is_empty()),
                HostedVaultScope::Org => {
                    let commands: Vec<HostedVaultOwnerCommand> =
                        relation.owner_policies.iter().map(|(_, command)| *command).collect();
                    assert!(
                        commands == [HostedVaultOwnerCommand::All]
                            || commands
                                == [
                                    HostedVaultOwnerCommand::Insert,
                                    HostedVaultOwnerCommand::Update
                                ],
                        "{} owner policies {commands:?}",
                        relation.table
                    );
                }
            }
        }
    }

    /// The SQLite split migration `20261004000001_vault_storage_split` moves
    /// every personal (NULL-org) row into the `user_vault_*` relations and
    /// keeps every organization row, by id and content, in a rebuilt relation
    /// whose `org_id` is NOT NULL and leads its key. The directory's new key
    /// admits one user's entry for the same team and member in two
    /// organizations, which the old key refused. The down migration refuses
    /// while such an entry exists (its transaction changes nothing), and once
    /// it is gone restores the old shape with every row, personal rows NULL-org
    /// again.
    #[tokio::test]
    async fn sqlite_vault_storage_split_moves_personal_rows_and_keeps_every_row() {
        const SPLIT: i64 = 20261004000001;
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open sqlite");
        let mut pending = Vec::new();
        for migration in crate::migrations::SQLITE_MIGRATOR.iter() {
            if migration.migration_type.is_down_migration() {
                continue;
            }
            // Later migrations are not applied: the test pins the database
            // state just before, and just after, the split.
            if migration.version > SPLIT {
                continue;
            }
            if migration.version == SPLIT {
                pending.push(migration);
                continue;
            }
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&pool)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "apply {} {}: {error}",
                        migration.version, migration.description
                    )
                });
        }
        let pending_versions: Vec<i64> =
            pending.iter().map(|migration| migration.version).collect();
        assert_eq!(
            pending_versions,
            vec![SPLIT],
            "this test pins the vault storage split"
        );
        sqlx::raw_sql(
            "INSERT INTO users (id, email, created_at, updated_at) VALUES \
               ('ux', 'x@t', 't', 't'), ('uy', 'y@t', 't', 't'); \
             INSERT INTO vault_devices (id, user_id, org_id, device_id, device_name, \
                 x25519_public, ed25519_public, wrapped_umk, inviter_signature, \
                 identity_x25519_public, identity_ed25519_public, created_at, updated_at) VALUES \
               ('d1', 'ux', NULL, 'laptop', 'L', 'x1', 'e1', 'umk-x', 'sig', 'ix', 'ie', 't1', 'u1'), \
               ('d2', 'ux', 'org-a', 'laptop', 'L', 'x2', 'e2', 'umk-xa', '', 'ix', 'ie', 't2', 'u2'), \
               ('d3', 'uy', 'org-b', 'phone', 'P', 'x3', 'e3', 'umk-yb', '', 'iy', 'ie', 't3', 'u3'); \
             INSERT INTO vault_objects (id, user_id, org_id, object_id, version, ciphertext, \
                 created_at, updated_at) VALUES \
               ('o1', 'ux', NULL, 'cred', 3, 'c-x', 't1', 'u1'), \
               ('o2', 'uy', NULL, 'cred', 1, 'c-y', 't2', 'u2'), \
               ('o3', 'ux', 'org-a', 'cred', 7, 'c-xa', 't3', 'u3'); \
             INSERT INTO vault_team_members (id, user_id, org_id, team_id, member_id, \
                 x25519_public, ed25519_public, is_refresher, created_at, updated_at) VALUES \
               ('m1', 'ux', NULL, 'eng', 'x', 'kx', 'ex', 1, 't1', 'u1'), \
               ('m2', 'ux', 'org-a', 'ops', 'x', 'kx', 'ex', 0, 't2', 'u2')",
        )
        .execute(&pool)
        .await
        .expect("seed pre-split vault rows");

        let mut tx = pool.begin().await.expect("begin the split");
        for migration in pending {
            sqlx::raw_sql(migration.sql.as_ref())
                .execute(&mut *tx)
                .await
                .expect("apply the vault storage split");
        }
        tx.commit().await.expect("commit the split");

        let rows = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>(sql)
                    .fetch_all(&pool)
                    .await
                    .unwrap_or_else(|error| panic!("{sql}: {error}"))
            }
        };
        let split = (
            rows(
                "SELECT id || ':' || user_id || ':' || device_id || ':' || wrapped_umk || ':' \
                    || inviter_signature || ':' || created_at || ':' || updated_at \
                 FROM user_vault_devices ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || org_id || ':' || user_id || ':' || device_id || ':' \
                    || wrapped_umk FROM vault_devices ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || user_id || ':' || object_id || ':' || version || ':' \
                    || ciphertext FROM user_vault_objects ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || org_id || ':' || user_id || ':' || object_id || ':' \
                    || version || ':' || ciphertext FROM vault_objects ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || user_id || ':' || team_id || ':' || member_id || ':' \
                    || is_refresher FROM user_vault_team_members ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || org_id || ':' || team_id || ':' || member_id \
                 FROM vault_team_members ORDER BY id",
            )
            .await,
            rows(
                "SELECT m.name || ':' || p.\"notnull\" FROM sqlite_master m \
                   JOIN pragma_table_info(m.name) p ON p.name = 'org_id' \
                 WHERE m.type = 'table' AND m.name IN ('vault_devices', 'vault_objects', \
                   'vault_team_members') ORDER BY m.name",
            )
            .await,
        );
        let second_org = sqlx::raw_sql(
            "INSERT INTO vault_team_members (id, user_id, org_id, team_id, member_id, \
                 x25519_public, ed25519_public, is_refresher, created_at, updated_at) \
             VALUES ('m3', 'ux', 'org-b', 'ops', 'x', 'kx', 'ex', 0, 't', 't')",
        )
        .execute(&pool)
        .await
        .map(|done| done.rows_affected())
        .map_err(|error| error.to_string());
        let null_org_refused = sqlx::raw_sql(
            "INSERT INTO vault_objects (id, user_id, org_id, object_id, version, ciphertext, \
                 created_at, updated_at) VALUES ('o9', 'ux', NULL, 'late', 1, 'c', 't', 't')",
        )
        .execute(&pool)
        .await
        .is_err();
        assert_eq!(
            split,
            (
                vec!["d1:ux:laptop:umk-x:sig:t1:u1".to_string()],
                vec![
                    "d2:org-a:ux:laptop:umk-xa".to_string(),
                    "d3:org-b:uy:phone:umk-yb".to_string(),
                ],
                vec![
                    "o1:ux:cred:3:c-x".to_string(),
                    "o2:uy:cred:1:c-y".to_string()
                ],
                vec!["o3:org-a:ux:cred:7:c-xa".to_string()],
                vec!["m1:ux:eng:x:1".to_string()],
                vec!["m2:org-a:ops:x".to_string()],
                vec![
                    "vault_devices:1".to_string(),
                    "vault_objects:1".to_string(),
                    "vault_team_members:1".to_string(),
                ],
            ),
            "the split must move personal rows, keep organization rows, and key the \
             organization relations by a NOT NULL org_id"
        );
        assert_eq!(
            second_org,
            Ok(1),
            "one entry in two organizations is admitted"
        );
        assert!(
            null_org_refused,
            "an organization relation refuses a NULL org_id"
        );

        let down = crate::migrations::SQLITE_MIGRATOR
            .iter()
            .find(|migration| {
                migration.version == SPLIT && migration.migration_type.is_down_migration()
            })
            .expect("the split's down migration is embedded");
        let mut tx = pool.begin().await.expect("begin the refused revert");
        let refused = sqlx::raw_sql(down.sql.as_ref()).execute(&mut *tx).await.is_err();
        tx.rollback().await.expect("roll the refused revert back");
        assert!(
            refused,
            "the old directory key cannot hold one entry in two organizations"
        );
        sqlx::raw_sql("DELETE FROM vault_team_members WHERE id = 'm3'")
            .execute(&pool)
            .await
            .expect("drop the second organization's entry");
        let mut tx = pool.begin().await.expect("begin the revert");
        sqlx::raw_sql(down.sql.as_ref())
            .execute(&mut *tx)
            .await
            .expect("revert the split");
        tx.commit().await.expect("commit the revert");
        let reverted = (
            rows(
                "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || wrapped_umk \
                 FROM vault_devices ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || version || ':' \
                    || ciphertext FROM vault_objects ORDER BY id",
            )
            .await,
            rows(
                "SELECT id || ':' || COALESCE(org_id, 'NULL') || ':' || is_refresher \
                 FROM vault_team_members ORDER BY id",
            )
            .await,
            rows(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                   AND name LIKE 'user_vault_%' ORDER BY name",
            )
            .await,
        );
        pool.close().await;
        assert_eq!(
            reverted,
            (
                vec![
                    "d1:NULL:umk-x".to_string(),
                    "d2:org-a:umk-xa".to_string(),
                    "d3:org-b:umk-yb".to_string(),
                ],
                vec![
                    "o1:NULL:3:c-x".to_string(),
                    "o2:NULL:1:c-y".to_string(),
                    "o3:org-a:7:c-xa".to_string(),
                ],
                vec!["m1:NULL:1".to_string(), "m2:org-a:0".to_string()],
                Vec::<String>::new(),
            ),
            "the revert must restore every row, personal rows with a NULL org_id"
        );
    }
}
