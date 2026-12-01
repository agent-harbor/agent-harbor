// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owners of the inbound email bridge's login mailboxes: the storage of
//! the production login-mailbox entry point
//! (`specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point"; Inbound Email M3B; migration
//! `20261018000002_inbound_login_mailbox_owners`).
//!
//! A login mailbox is one credential account of one owner,
//! `(org_id, user_id, account)`. Its row in `inbound_login_mailbox_owners`
//! carries a deployment-unique `mailbox_id`, and that id — never the account
//! name — is the account key of every row of the two tenant-less tables
//! [`crate::InboundLoginMailboxStore`] keeps (`inbound_login_addresses`,
//! `inbound_login_requests`). Two owners who both name an account
//! `claude-work` therefore never share a registry key, a pending login or a
//! held mail.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! organization-scoped transaction ([`crate::Database::begin_tenant_tx`] on
//! hosted PostgreSQL, where the owner table is under forced row-level
//! security keyed by `org_id`; a plain transaction elsewhere). Each function
//! reads or locks the owner row **first**, filtered by the owner, and only
//! then touches the tenant-less rows by the mailbox id it found, so a caller
//! can reach the tenant-less rows of its own mailboxes only.
//!
//! The functions that change more than one row are atomic when the caller
//! commits the transaction they ran in:
//!
//! * [`InboundLoginMailboxOwners::rotate`] — the owner row's `UPDATE` first
//!   (it takes the row lock, so concurrent rotations of one mailbox
//!   serialize), then the caller mints the fresh address from the row, every
//!   registered address of the mailbox is deleted, its pending logins (and
//!   their held mail) are deleted, and the fresh address is registered:
//!   exactly one address is registered afterwards, also under concurrent
//!   rotations.
//! * [`InboundLoginMailboxOwners::delete`] — the owner row's `DELETE` first,
//!   then the mailbox's addresses and pending logins.
//! * [`InboundLoginMailboxOwners::open_pending`] — the owner row's `UPDATE`
//!   first (recording the login's sender profile), then every other pending
//!   login of the mailbox is deleted (superseded) and the new one inserted.
//! * [`InboundLoginMailboxOwners::create`] — the per-user cap is counted and
//!   the row inserted under a lock that serializes the owner's mints: a
//!   transaction-scoped advisory lock keyed by `(org_id, user_id)` on
//!   PostgreSQL, the database writer lock on SQLite (the transaction writes
//!   first, `specs/State-Persistence.md` "A transaction that will write must
//!   write first").
//!
//! On SQLite every multi-row function's first statement is a write, so a
//! transaction it starts takes the writer lock before it reads.
//!
//! Nothing here logs; no row holds a token or an address (only the token's
//! SHA-256, [`crate::login_token_sha256`]).

use sqlx::Row;

use crate::Result;
use crate::db_time::conn_is_postgres;
use crate::dialect::portable_conn;
use crate::inbound_login_mailboxes::{LoginRequestRow, REQUEST_COLUMNS, request_row};

/// The table this module stores.
pub const LOGIN_MAILBOX_OWNERS_TABLE: &str = "inbound_login_mailbox_owners";

/// The namespace of the advisory lock that serializes one owner's mints on
/// PostgreSQL.
const CREATE_LOCK_NAMESPACE: &str = "ah:inbound_login_mailbox_owners:create:";

/// The columns of an owner row, in [`owner_row`]'s order.
const OWNER_COLUMNS: &str = "mailbox_id, org_id, user_id, account, slug, created_at, rotated_at, \
     pending_profile, channel_state, pending_purpose, probe_taken_nonce, activated_at";

/// A mailbox whose login mail is consumed (M3B registrations, and Tier-2
/// ones after the gate activated them).
pub const CHANNEL_STATE_ACTIVE: &str = "active";
/// A Tier-2 registration that has not passed the scope and delivery gate:
/// only probes and forwarding confirmations are opened
/// (`specs/Email-Login-Link-Forwarding.md` § 5, "Activation").
pub const CHANNEL_STATE_PENDING_VERIFICATION: &str = "pending-verification";

/// One login mailbox, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginMailboxOwnerRow {
    /// The deployment-unique mailbox id (UUIDv7, hyphenated): the account key
    /// of the mailbox's rows in the tenant-less login tables.
    pub mailbox_id: String,
    /// The owner's organization.
    pub org_id: String,
    /// The owner.
    pub user_id: String,
    /// The registry account name.
    pub account: String,
    /// The user slug of the registered address, `None` under a slug-less
    /// template.
    pub slug: Option<String>,
    /// When the mailbox was set up, Unix milliseconds.
    pub created_at: i64,
    /// When the address was last rotated, Unix milliseconds.
    pub rotated_at: Option<i64>,
    /// The sender profile of the mailbox's open pending login, if one was
    /// opened since the last rotation (meaningful only while that login
    /// exists).
    pub pending_profile: Option<String>,
    /// [`CHANNEL_STATE_ACTIVE`] or [`CHANNEL_STATE_PENDING_VERIFICATION`].
    pub channel_state: String,
    /// Why the open pending login was opened (`login` or `probe`; `None` for
    /// one opened before the channel state existed, which is a login).
    pub pending_purpose: Option<String>,
    /// The nonce of the last probe login taken.
    pub probe_taken_nonce: Option<String>,
    /// When a Tier-2 mailbox was activated, Unix milliseconds.
    pub activated_at: Option<i64>,
}

fn owner_row(row: &sqlx::any::AnyRow) -> Result<LoginMailboxOwnerRow> {
    Ok(LoginMailboxOwnerRow {
        mailbox_id: row.try_get("mailbox_id")?,
        org_id: row.try_get("org_id")?,
        user_id: row.try_get("user_id")?,
        account: row.try_get("account")?,
        slug: row.try_get("slug")?,
        created_at: row.try_get("created_at")?,
        rotated_at: row.try_get("rotated_at")?,
        pending_profile: row.try_get("pending_profile")?,
        channel_state: row.try_get("channel_state")?,
        pending_purpose: row.try_get("pending_purpose")?,
        probe_taken_nonce: row.try_get("probe_taken_nonce")?,
        activated_at: row.try_get("activated_at")?,
    })
}

/// A login mailbox to set up.
#[derive(Debug, Clone, Copy)]
pub struct NewLoginMailbox<'a> {
    /// The fresh mailbox id.
    pub mailbox_id: &'a str,
    /// The owner's organization.
    pub org_id: &'a str,
    /// The owner.
    pub user_id: &'a str,
    /// The registry account name.
    pub account: &'a str,
    /// The user slug of the address, `None` under a slug-less template.
    pub slug: Option<&'a str>,
    /// The SHA-256 of the fresh login token ([`crate::login_token_sha256`]).
    pub token_sha256: &'a str,
    /// The current time, Unix milliseconds.
    pub created_at: i64,
    /// The owner's mailbox cap (`inbound-email.max-login-mailboxes-per-user`).
    pub max_per_user: u64,
    /// The channel state it starts in: [`CHANNEL_STATE_ACTIVE`] (manual and
    /// playbook registrations) or [`CHANNEL_STATE_PENDING_VERIFICATION`]
    /// (Tier 2).
    pub channel_state: &'a str,
}

/// Outcome of [`InboundLoginMailboxOwners::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginMailboxCreateOutcome {
    /// The mailbox exists now and its address is registered.
    Created(Box<LoginMailboxOwnerRow>),
    /// The owner already has a mailbox for the account. Nothing was written.
    Exists,
    /// The owner is at the cap. Nothing was written.
    LimitReached {
        /// The cap that was reached.
        limit: u64,
    },
}

/// A pending login to open for a mailbox
/// ([`InboundLoginMailboxOwners::open_pending`]); its account key is the
/// mailbox's id.
#[derive(Debug, Clone, Copy)]
pub struct NewPendingLogin<'a> {
    /// The correlation nonce (the row's key).
    pub nonce: &'a str,
    /// The lowercase sender domains the login accepts.
    pub allowed_sender_domains: &'a [String],
    /// A substring the subject must contain, if any.
    pub subject_contains: Option<&'a str>,
    /// When the login was opened, Unix milliseconds.
    pub issued_at: i64,
    /// When its window ends, Unix milliseconds.
    pub expires_at: i64,
}

/// One row of a mailbox's arrival record (metadata only: no subject, body,
/// address, link or code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginArrivalRow {
    /// When the message arrived, Unix milliseconds.
    pub arrived_at: i64,
    /// The authenticated sender domain, or the `From:` domain when it did
    /// not authenticate.
    pub sender_domain: String,
    /// Whether it authenticated.
    pub authenticated: bool,
    /// The dispatch outcome.
    pub outcome: String,
}

/// Outcome of [`InboundLoginMailboxOwners::close_pending`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClosePendingOutcome {
    /// The owner has no such mailbox.
    NoMailbox,
    /// The login was open and is closed now.
    Closed(LoginMailboxOwnerRow),
    /// The mailbox exists but has no open login with that nonce (consumed,
    /// closed, superseded or pruned).
    NotOpen(LoginMailboxOwnerRow),
}

/// The fresh address of a rotation, as [`InboundLoginMailboxOwners::rotate`]'s
/// `mint` returns it.
#[derive(Debug)]
pub struct RotatedAddress<T> {
    /// The SHA-256 of the fresh token ([`crate::login_token_sha256`]).
    pub token_sha256: String,
    /// The slug of the fresh address (`None` under a slug-less template).
    pub slug: Option<String>,
    /// What the caller wants back (the address it minted).
    pub value: T,
}

/// What [`InboundLoginMailboxOwners::rotate`] or
/// [`InboundLoginMailboxOwners::delete`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginMailboxChange {
    /// The owner row (after a rotation; as it was, for a deletion).
    pub owner: LoginMailboxOwnerRow,
    /// How many registered addresses of the mailbox were unregistered.
    pub unregistered_addresses: u64,
    /// The nonces of the pending logins that were closed, held mail included.
    pub closed_logins: Vec<String>,
}

/// The owner-scoped operations over `inbound_login_mailbox_owners` and the
/// tenant-less login tables (module documentation).
pub struct InboundLoginMailboxOwners;

impl InboundLoginMailboxOwners {
    /// Set up a login mailbox: the owner row and the registration of its
    /// first address. The caller commits only on
    /// [`LoginMailboxCreateOutcome::Created`] and rolls back otherwise (on
    /// PostgreSQL a refused insert leaves the transaction aborted).
    pub async fn create(
        conn: &mut sqlx::AnyConnection,
        new: &NewLoginMailbox<'_>,
    ) -> Result<LoginMailboxCreateOutcome> {
        lock_owner_mints(conn, new.org_id, new.user_id).await?;

        let exists = portable_conn(
            conn,
            "SELECT COUNT(*) FROM inbound_login_mailbox_owners \
             WHERE org_id = ? AND user_id = ? AND account = ?",
        );
        let existing: i64 = sqlx::query_scalar(&exists)
            .bind(new.org_id)
            .bind(new.user_id)
            .bind(new.account)
            .fetch_one(&mut *conn)
            .await?;
        if existing > 0 {
            return Ok(LoginMailboxCreateOutcome::Exists);
        }
        let count = portable_conn(
            conn,
            "SELECT COUNT(*) FROM inbound_login_mailbox_owners WHERE org_id = ? AND user_id = ?",
        );
        let owned: i64 = sqlx::query_scalar(&count)
            .bind(new.org_id)
            .bind(new.user_id)
            .fetch_one(&mut *conn)
            .await?;
        if u64::try_from(owned).unwrap_or(u64::MAX) >= new.max_per_user {
            return Ok(LoginMailboxCreateOutcome::LimitReached {
                limit: new.max_per_user,
            });
        }

        let insert = portable_conn(
            conn,
            "INSERT INTO inbound_login_mailbox_owners \
               (mailbox_id, org_id, user_id, account, slug, created_at, channel_state) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        );
        let inserted = sqlx::query(&insert)
            .bind(new.mailbox_id)
            .bind(new.org_id)
            .bind(new.user_id)
            .bind(new.account)
            .bind(new.slug)
            .bind(new.created_at)
            .bind(new.channel_state)
            .execute(&mut *conn)
            .await;
        match inserted {
            Ok(_) => {}
            // The lock makes this unreachable between this server's mints;
            // the unique constraint is the backstop.
            Err(error) if crate::branch_workspaces::is_unique_violation(&error) => {
                return Ok(LoginMailboxCreateOutcome::Exists);
            }
            Err(error) => return Err(error.into()),
        }
        register_address(
            conn,
            new.token_sha256,
            new.mailbox_id,
            new.slug,
            new.created_at,
        )
        .await?;

        let owner = Self::get(conn, new.org_id, new.user_id, new.account)
            .await?
            .ok_or_else(|| crate::Error::generic("a created login mailbox is not readable"))?;
        Ok(LoginMailboxCreateOutcome::Created(Box::new(owner)))
    }

    /// Make the transaction on `conn` write-first, for a caller that reads
    /// the owner row before it writes (an open or an activation checks the
    /// mailbox's state first). A deferred SQLite transaction that read first
    /// fails at once with `SQLITE_BUSY` when it must become a writer while
    /// another connection holds the write lock, which the busy timeout does
    /// not wait out (specs/State-Persistence.md, "A transaction that will
    /// write must write first"); this no-op write takes the writer first and
    /// waits for it. Nothing on PostgreSQL, where the owner-row `UPDATE`
    /// serializes the write.
    pub async fn take_writer(conn: &mut sqlx::AnyConnection) -> Result<()> {
        if !conn_is_postgres(conn) {
            sqlx::query("UPDATE inbound_login_mailbox_owners SET user_id = user_id WHERE 1 = 0")
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    /// The owner's mailbox for `account`, if any.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
    ) -> Result<Option<LoginMailboxOwnerRow>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {OWNER_COLUMNS} FROM inbound_login_mailbox_owners \
                 WHERE org_id = ? AND user_id = ? AND account = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(owner_row).transpose()
    }

    /// Every mailbox of the owner, ordered by account name.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
    ) -> Result<Vec<LoginMailboxOwnerRow>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {OWNER_COLUMNS} FROM inbound_login_mailbox_owners \
                 WHERE org_id = ? AND user_id = ? ORDER BY account"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(user_id).fetch_all(&mut *conn).await?;
        rows.iter().map(owner_row).collect()
    }

    /// Rotate the owner's mailbox for `account` (module documentation): the
    /// owner row is updated first (taking its lock), then `mint` is given the
    /// row and returns the fresh address's token hash and slug, every address
    /// and pending login of the mailbox is deleted, and the fresh address is
    /// registered. `None` when the owner has no such mailbox. `mint` runs
    /// inside the transaction, so it must not block; its error rolls nothing
    /// back by itself (the caller drops the transaction).
    pub async fn rotate<T>(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
        now: i64,
        mint: impl FnOnce(&LoginMailboxOwnerRow) -> Result<RotatedAddress<T>>,
    ) -> Result<Option<(LoginMailboxChange, T)>> {
        // The owner row first: its update takes the row lock (and on SQLite
        // the writer lock), so concurrent rotations of one mailbox serialize.
        let update = portable_conn(
            conn,
            "UPDATE inbound_login_mailbox_owners SET rotated_at = ?, pending_profile = NULL \
             WHERE org_id = ? AND user_id = ? AND account = ?",
        );
        let updated = sqlx::query(&update)
            .bind(now)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if updated == 0 {
            return Ok(None);
        }
        let mut owner = Self::get(conn, org_id, user_id, account)
            .await?
            .ok_or_else(|| crate::Error::generic("a rotated login mailbox is not readable"))?;
        let rotated = mint(&owner)?;
        if rotated.slug != owner.slug {
            // The deployment's address template changed shape since setup.
            let slug = portable_conn(
                conn,
                "UPDATE inbound_login_mailbox_owners SET slug = ? WHERE mailbox_id = ?",
            );
            sqlx::query(&slug)
                .bind(rotated.slug.as_deref())
                .bind(&owner.mailbox_id)
                .execute(&mut *conn)
                .await?;
            owner.slug = rotated.slug.clone();
        }
        let (unregistered_addresses, closed_logins) =
            clear_mailbox_rows(conn, &owner.mailbox_id).await?;
        register_address(
            conn,
            &rotated.token_sha256,
            &owner.mailbox_id,
            rotated.slug.as_deref(),
            now,
        )
        .await?;
        Ok(Some((
            LoginMailboxChange {
                owner,
                unregistered_addresses,
                closed_logins,
            },
            rotated.value,
        )))
    }

    /// Revoke the owner's mailbox for `account`: delete the owner row, its
    /// registered addresses and its pending logins with their held mail
    /// (module documentation). `None` when the owner has no such mailbox.
    pub async fn delete(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
    ) -> Result<Option<LoginMailboxChange>> {
        let delete = portable_conn(
            conn,
            &format!(
                "DELETE FROM inbound_login_mailbox_owners \
                 WHERE org_id = ? AND user_id = ? AND account = ? \
                 RETURNING {OWNER_COLUMNS}"
            ),
        );
        let row = sqlx::query(&delete)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(owner) = row.as_ref().map(owner_row).transpose()? else {
            return Ok(None);
        };
        let (unregistered_addresses, closed_logins) =
            clear_mailbox_rows(conn, &owner.mailbox_id).await?;
        Ok(Some(LoginMailboxChange {
            owner,
            unregistered_addresses,
            closed_logins,
        }))
    }

    /// Open a pending login for the owner's mailbox for `account`, recording
    /// its sender `profile`, and close (supersede) every other pending login
    /// of the mailbox with its held mail. Returns the mailbox and the nonces
    /// of the superseded logins, or `None` when the owner has no such
    /// mailbox.
    pub async fn open_pending(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
        login: &NewPendingLogin<'_>,
        profile: &str,
    ) -> Result<Option<(LoginMailboxOwnerRow, Vec<String>)>> {
        Self::open_pending_with_purpose(conn, org_id, user_id, account, login, profile, "login")
            .await
    }

    /// [`Self::open_pending`], recording why the login is opened: `login`, or
    /// `probe` (the Tier-2 gate's positive delivery probe, whose link or code
    /// the take wipes).
    pub async fn open_pending_with_purpose(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
        login: &NewPendingLogin<'_>,
        profile: &str,
        purpose: &str,
    ) -> Result<Option<(LoginMailboxOwnerRow, Vec<String>)>> {
        // The owner row first: its update takes the row lock, so two opens of
        // one mailbox serialize and exactly one login stays open.
        let update = portable_conn(
            conn,
            "UPDATE inbound_login_mailbox_owners SET pending_profile = ?, pending_purpose = ? \
             WHERE org_id = ? AND user_id = ? AND account = ?",
        );
        let updated = sqlx::query(&update)
            .bind(profile)
            .bind(purpose)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if updated == 0 {
            return Ok(None);
        }
        let owner = Self::get(conn, org_id, user_id, account)
            .await?
            .ok_or_else(|| crate::Error::generic("a login mailbox is not readable"))?;

        let superseded = delete_pending_logins(conn, &owner.mailbox_id).await?;
        let insert = portable_conn(
            conn,
            "INSERT INTO inbound_login_requests \
               (nonce, account, allowed_sender_domains, subject_contains, issued_at, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        );
        sqlx::query(&insert)
            .bind(login.nonce)
            .bind(&owner.mailbox_id)
            .bind(serde_json::to_string(login.allowed_sender_domains)?)
            .bind(login.subject_contains)
            .bind(login.issued_at)
            .bind(login.expires_at)
            .execute(&mut *conn)
            .await?;
        Ok(Some((owner, superseded)))
    }

    /// The pending logins of a mailbox (expired ones included until a later
    /// operation prunes them), oldest first. The caller found `mailbox_id`
    /// through an owner-scoped read.
    pub async fn pending_logins(
        conn: &mut sqlx::AnyConnection,
        mailbox_id: &str,
    ) -> Result<Vec<LoginRequestRow>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {REQUEST_COLUMNS} FROM inbound_login_requests \
                 WHERE account = ? ORDER BY issued_at, nonce"
            ),
        );
        let rows = sqlx::query(&sql).bind(mailbox_id).fetch_all(&mut *conn).await?;
        rows.iter().map(request_row).collect()
    }

    /// Close the pending login `nonce` of the owner's mailbox for `account`,
    /// deleting its held mail. The delete is the first statement and reaches
    /// only a login of that owner's mailbox.
    pub async fn close_pending(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
        nonce: &str,
    ) -> Result<ClosePendingOutcome> {
        let sql = portable_conn(
            conn,
            "DELETE FROM inbound_login_requests WHERE nonce = ? AND account IN \
               (SELECT mailbox_id FROM inbound_login_mailbox_owners \
                WHERE org_id = ? AND user_id = ? AND account = ?)",
        );
        let closed = sqlx::query(&sql)
            .bind(nonce)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0;
        Ok(match Self::get(conn, org_id, user_id, account).await? {
            None => ClosePendingOutcome::NoMailbox,
            Some(owner) if closed => ClosePendingOutcome::Closed(owner),
            Some(owner) => ClosePendingOutcome::NotOpen(owner),
        })
    }

    /// Record that the probe login `nonce` of the mailbox `mailbox_id` was
    /// taken (Tier 2: an activation's record must name it). The caller found
    /// `mailbox_id` through an owner-scoped read.
    pub async fn record_probe_taken(
        conn: &mut sqlx::AnyConnection,
        mailbox_id: &str,
        nonce: &str,
    ) -> Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE inbound_login_mailbox_owners SET probe_taken_nonce = ? WHERE mailbox_id = ?",
        );
        sqlx::query(&sql).bind(nonce).bind(mailbox_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// Move the owner's mailbox for `account` from
    /// [`CHANNEL_STATE_PENDING_VERIFICATION`] to [`CHANNEL_STATE_ACTIVE`],
    /// storing the verification `record` (JSON, secret-free) and the time.
    /// `None` when the owner has no such mailbox in that state; the caller
    /// checked the record first.
    pub async fn activate(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        account: &str,
        record: &str,
        now: i64,
    ) -> Result<Option<LoginMailboxOwnerRow>> {
        let sql = portable_conn(
            conn,
            "UPDATE inbound_login_mailbox_owners \
             SET channel_state = ?, verification_record = ?, activated_at = ? \
             WHERE org_id = ? AND user_id = ? AND account = ? AND channel_state = ?",
        );
        let updated = sqlx::query(&sql)
            .bind(CHANNEL_STATE_ACTIVE)
            .bind(record)
            .bind(now)
            .bind(org_id)
            .bind(user_id)
            .bind(account)
            .bind(CHANNEL_STATE_PENDING_VERIFICATION)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if updated == 0 {
            return Ok(None);
        }
        Self::get(conn, org_id, user_id, account).await
    }

    /// The arrival record of the mailbox `mailbox_id` since `since` (Unix
    /// milliseconds), oldest first. The caller found `mailbox_id` through an
    /// owner-scoped read.
    pub async fn arrivals(
        conn: &mut sqlx::AnyConnection,
        mailbox_id: &str,
        since: i64,
    ) -> Result<Vec<LoginArrivalRow>> {
        let sql = portable_conn(
            conn,
            "SELECT arrived_at, sender_domain, authenticated, outcome FROM inbound_login_arrivals \
             WHERE mailbox_id = ? AND arrived_at >= ? ORDER BY arrived_at, id",
        );
        let rows = sqlx::query(&sql).bind(mailbox_id).bind(since).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(LoginArrivalRow {
                    arrived_at: row.try_get("arrived_at")?,
                    sender_domain: row.try_get("sender_domain")?,
                    authenticated: row.try_get::<i64, _>("authenticated")? != 0,
                    outcome: row.try_get("outcome")?,
                })
            })
            .collect()
    }

    /// How many addresses are registered for a mailbox (diagnostics and
    /// tests: the invariant is exactly one while the mailbox exists).
    pub async fn registered_address_count(
        conn: &mut sqlx::AnyConnection,
        mailbox_id: &str,
    ) -> Result<u64> {
        let sql = portable_conn(
            conn,
            "SELECT COUNT(*) FROM inbound_login_addresses WHERE account = ?",
        );
        let count: i64 = sqlx::query_scalar(&sql).bind(mailbox_id).fetch_one(&mut *conn).await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }
}

/// Serialize the mints of one owner (module documentation). As the first
/// statement of the caller's transaction it also makes a SQLite transaction
/// write-first.
async fn lock_owner_mints(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    user_id: &str,
) -> Result<()> {
    if conn_is_postgres(conn) {
        // Length-prefixed so no two owners share a key; a collision of the
        // hashed key would only serialize two owners' mints.
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))")
            .bind(format!(
                "{CREATE_LOCK_NAMESPACE}{}:{org_id}:{user_id}",
                org_id.len()
            ))
            .execute(&mut *conn)
            .await?;
    } else {
        sqlx::query("UPDATE inbound_login_mailbox_owners SET user_id = user_id WHERE 1 = 0")
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Register the token hashing to `token_sha256` for the mailbox `mailbox_id`.
async fn register_address(
    conn: &mut sqlx::AnyConnection,
    token_sha256: &str,
    mailbox_id: &str,
    slug: Option<&str>,
    created_at: i64,
) -> Result<()> {
    let sql = portable_conn(
        conn,
        "INSERT INTO inbound_login_addresses (token_sha256, account, slug, created_at) \
         VALUES (?, ?, ?, ?)",
    );
    sqlx::query(&sql)
        .bind(token_sha256)
        .bind(mailbox_id)
        .bind(slug)
        .bind(created_at)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Delete every pending login of a mailbox, with its held mail; the deleted
/// nonces.
async fn delete_pending_logins(
    conn: &mut sqlx::AnyConnection,
    mailbox_id: &str,
) -> Result<Vec<String>> {
    let sql = portable_conn(
        conn,
        "DELETE FROM inbound_login_requests WHERE account = ? RETURNING nonce",
    );
    let rows = sqlx::query(&sql).bind(mailbox_id).fetch_all(&mut *conn).await?;
    let mut nonces = rows
        .iter()
        .map(|row| row.try_get::<String, _>("nonce"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    nonces.sort();
    Ok(nonces)
}

/// Unregister every address of a mailbox and close its pending logins.
async fn clear_mailbox_rows(
    conn: &mut sqlx::AnyConnection,
    mailbox_id: &str,
) -> Result<(u64, Vec<String>)> {
    let sql = portable_conn(
        conn,
        "DELETE FROM inbound_login_addresses WHERE account = ?",
    );
    let unregistered =
        sqlx::query(&sql).bind(mailbox_id).execute(&mut *conn).await?.rows_affected();
    let closed = delete_pending_logins(conn, mailbox_id).await?;
    Ok((unregistered, closed))
}

#[cfg(test)]
mod tests {
    //! Unit tests over an in-memory SQLite database; the PostgreSQL and
    //! concurrency behavior is tested in
    //! `tests/inbound_login_mailbox_owners.rs`.

    use super::*;
    use crate::Database;

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    fn new_mailbox<'a>(
        mailbox_id: &'a str,
        account: &'a str,
        token: &'a str,
    ) -> NewLoginMailbox<'a> {
        NewLoginMailbox {
            mailbox_id,
            org_id: ORG,
            user_id: "user-a",
            account,
            slug: Some("user-a"),
            token_sha256: token,
            created_at: 1_000,
            max_per_user: 2,
            channel_state: CHANNEL_STATE_ACTIVE,
        }
    }

    #[tokio::test]
    async fn create_refuses_duplicates_and_the_cap() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.pool().begin().await.expect("tx");
        let first = InboundLoginMailboxOwners::create(
            tx.as_mut(),
            &new_mailbox(
                "018f0000-0000-7000-8000-000000000001",
                "acct-one",
                &"a".repeat(64),
            ),
        )
        .await
        .expect("create");
        assert!(matches!(first, LoginMailboxCreateOutcome::Created(_)));
        assert_eq!(
            InboundLoginMailboxOwners::create(
                tx.as_mut(),
                &new_mailbox(
                    "018f0000-0000-7000-8000-000000000002",
                    "acct-one",
                    &"b".repeat(64)
                ),
            )
            .await
            .expect("duplicate"),
            LoginMailboxCreateOutcome::Exists
        );
        assert!(matches!(
            InboundLoginMailboxOwners::create(
                tx.as_mut(),
                &new_mailbox(
                    "018f0000-0000-7000-8000-000000000003",
                    "acct-two",
                    &"c".repeat(64)
                ),
            )
            .await
            .expect("second"),
            LoginMailboxCreateOutcome::Created(_)
        ));
        assert_eq!(
            InboundLoginMailboxOwners::create(
                tx.as_mut(),
                &new_mailbox(
                    "018f0000-0000-7000-8000-000000000004",
                    "acct-three",
                    &"d".repeat(64)
                ),
            )
            .await
            .expect("cap"),
            LoginMailboxCreateOutcome::LimitReached { limit: 2 }
        );
        assert_eq!(
            InboundLoginMailboxOwners::list(tx.as_mut(), ORG, "user-a")
                .await
                .expect("list")
                .iter()
                .map(|row| row.account.as_str())
                .collect::<Vec<_>>(),
            ["acct-one", "acct-two"]
        );
        tx.commit().await.expect("commit");
    }
}
