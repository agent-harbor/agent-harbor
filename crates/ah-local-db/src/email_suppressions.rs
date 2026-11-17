// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The addresses an organization's mailboxes must no longer write to
//! (`specs/Communication-Channels.md` EML-AREQ2; migration
//! `20261113000400_email_first_messages`).
//!
//! An address is suppressed after
//!
//! * a **hard bounce**: a delivery status notification whose `Action` is
//!   `failed` with a permanent status class 5 (RFC 3464 § 2.3.3 and RFC 3463
//!   § 3.2, <https://www.rfc-editor.org/rfc/rfc3464#section-2.3.3>,
//!   <https://www.rfc-editor.org/rfc/rfc3463#section-3.2>), or
//! * a **complaint**: an abuse feedback report (RFC 5965,
//!   <https://www.rfc-editor.org/rfc/rfc5965>).
//!
//! A soft bounce (status class 4, a persistent transient failure) is not
//! recorded here: the address may well be reachable on the next attempt.
//!
//! Rows are scoped by organization. Every function runs on a caller-owned
//! connection, normally the caller's org-scoped transaction
//! ([`crate::Database::begin_tenant_tx`]).

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// Why an address is suppressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuppressionReason {
    /// A permanent delivery failure (RFC 3464 status 5.x.x).
    HardBounce,
    /// The recipient reported the message as abuse (RFC 5965).
    Complaint,
}

impl SuppressionReason {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HardBounce => "hard_bounce",
            Self::Complaint => "complaint",
        }
    }

    /// The reason stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hard_bounce" => Some(Self::HardBounce),
            "complaint" => Some(Self::Complaint),
            _ => None,
        }
    }
}

/// One suppressed address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suppression {
    /// The address, normalized by [`normalize_address`].
    pub address: String,
    /// Why it is suppressed.
    pub reason: SuppressionReason,
    /// The DSN status code (`5.1.1`) that caused it; empty for a complaint.
    pub code: String,
    /// The `channels` row of the mailbox that learned of it.
    pub channel_id: String,
    /// When it was suppressed.
    pub suppressed_at: String,
}

/// The longest address (RFC 5321 § 4.5.3.1.3, a path is at most 256 octets
/// including the angle brackets).
pub const MAX_ADDRESS_LEN: usize = 254;

/// An address as stored and compared: trimmed and lowercased. Only ASCII is
/// lowercased, as the domain part of an internationalized address is compared
/// in its punycode form. Empty when nothing is left.
pub fn normalize_address(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_ascii_lowercase()
}

/// The suppressions of one organization.
pub struct EmailSuppressions;

const COLUMNS: &str = "address, reason, code, channel_id, suppressed_at";

impl EmailSuppressions {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<Suppression> {
        let reason: String = row.try_get("reason")?;
        Ok(Suppression {
            address: row.try_get("address")?,
            reason: SuppressionReason::parse(&reason).ok_or_else(|| {
                crate::Error::generic(format!("{reason} is not an email suppression reason"))
            })?,
            code: row.try_get("code")?,
            channel_id: row.try_get("channel_id")?,
            suppressed_at: row.try_get("suppressed_at")?,
        })
    }

    /// Suppress `address` for `org_id`. A second suppression of the same
    /// address keeps the first (the earliest cause is the one on record).
    /// Returns the stored suppression.
    pub async fn suppress(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        address: &str,
        reason: SuppressionReason,
        code: &str,
        channel_id: &str,
    ) -> crate::Result<Suppression> {
        let address = normalize_address(address);
        if address.is_empty() || address.len() > MAX_ADDRESS_LEN {
            return Err(crate::Error::generic(
                "a suppressed address needs 1..=254 characters",
            ));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO email_suppressions ({COLUMNS}, org_id) \
                 VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, address) DO NOTHING"
            ),
        );
        sqlx::query(&sql)
            .bind(&address)
            .bind(reason.as_str())
            .bind(code)
            .bind(channel_id)
            .bind(&now)
            .bind(org_id)
            .execute(&mut *conn)
            .await?;
        Self::find(conn, org_id, &address)
            .await?
            .ok_or_else(|| crate::Error::generic("a recorded suppression is not readable"))
    }

    /// The suppression of `address` in `org_id`, when there is one.
    pub async fn find(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        address: &str,
    ) -> crate::Result<Option<Suppression>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM email_suppressions WHERE org_id = ? AND address = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(normalize_address(address))
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The suppressions of `org_id`, newest first.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> crate::Result<Vec<Suppression>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM email_suppressions WHERE org_id = ? \
                 ORDER BY suppressed_at DESC, address"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Lift the suppression of `address` in `org_id`. Returns whether there
    /// was one.
    pub async fn lift(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        address: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "DELETE FROM email_suppressions WHERE org_id = ? AND address = ?",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(normalize_address(address))
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }
}
