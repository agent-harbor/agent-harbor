// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a value of one column crosses between SQLite and PostgreSQL, and the
//! canonical form both sides hash (FHA-M5, "The copy tool").
//!
//! Each column gets a [`Codec`] from its pair of declared types: the SQLite
//! declared type (`PRAGMA table_info`, <https://www.sqlite.org/datatype3.html>)
//! and the PostgreSQL `information_schema.columns.data_type`. Only the pairs in
//! [`Codec::for_pair`] are known; any other pair makes the tool refuse before
//! it copies anything, as a table without a delta rule does.
//!
//! A value decodes from either side into a [`Canon`], the one form the
//! comparison, the hash and the writer use, so that a value means the same
//! thing on both sides:
//!
//! | SQLite | PostgreSQL | Canonical form |
//! |---|---|---|
//! | `TEXT` | `text` | the string, byte for byte; NULL is not `''` |
//! | `INTEGER` | `bigint`, `integer`, `smallint` | the integer (range-checked for the narrower types) |
//! | `INTEGER` 0 or 1 | `boolean` | the boolean; any other integer is refused |
//! | `TEXT` | `uuid` | the 16 bytes (case and hyphens do not matter) |
//! | `TEXT` | `jsonb` | the JSON value re-serialized with sorted object keys and no whitespace |
//! | `BLOB` | `bytea` | the bytes |
//! | `TEXT` | `timestamptz` | microseconds since the epoch, UTC |
//! | `REAL` | `double precision` | the IEEE 754 double's bits |
//! | `REAL` | `real` | the IEEE 754 single's bits (the value as PostgreSQL stores it) |
//!
//! SQLite stores any value in any column (type affinity, not types), so every
//! SQLite value is checked against its codec as it is read, by its storage
//! class; a value that does not fit is refused with its table, column and row
//! key, never coerced.

use std::cmp::Ordering;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use sha2::{Digest, Sha256};
use sqlx::{Row, TypeInfo, ValueRef};

/// The width of a PostgreSQL integer column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntWidth {
    /// `bigint`.
    I64,
    /// `integer`.
    I32,
    /// `smallint`.
    I16,
}

/// How one column's values cross between the two databases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    /// `TEXT` / `text`.
    Text,
    /// `INTEGER` / an integer type.
    Int(IntWidth),
    /// `INTEGER` 0 or 1 / `boolean`.
    Bool,
    /// `TEXT` / `uuid`.
    Uuid,
    /// `TEXT` / `jsonb`.
    Json,
    /// `BLOB` / `bytea`.
    Bytes,
    /// `TEXT` / `timestamp with time zone`.
    Timestamp,
    /// `REAL` / `double precision`.
    F64,
    /// `REAL` / `real`.
    F32,
}

impl Codec {
    /// The codec for a pair of declared types, or `None` for a pair the tool
    /// has no rule for.
    pub fn for_pair(sqlite_decl: &str, postgres_type: &str) -> Option<Self> {
        let sqlite = sqlite_decl.trim().to_ascii_uppercase();
        Some(match (sqlite.as_str(), postgres_type) {
            ("TEXT", "text") => Self::Text,
            ("INTEGER", "bigint") => Self::Int(IntWidth::I64),
            ("INTEGER", "integer") => Self::Int(IntWidth::I32),
            ("INTEGER", "smallint") => Self::Int(IntWidth::I16),
            ("INTEGER", "boolean") => Self::Bool,
            ("TEXT", "uuid") => Self::Uuid,
            ("TEXT", "jsonb") => Self::Json,
            ("BLOB", "bytea") => Self::Bytes,
            ("TEXT", "timestamp with time zone") => Self::Timestamp,
            ("REAL", "double precision") => Self::F64,
            ("REAL", "real") => Self::F32,
            _ => return None,
        })
    }

    /// Whether a column of this codec may be part of a merge key: its
    /// canonical order must be one both databases can produce with `ORDER BY`.
    pub fn orders_as_key(self) -> bool {
        matches!(self, Self::Text | Self::Int(_) | Self::Uuid | Self::Bytes)
    }

    /// The `ORDER BY` term for a key column of this codec on SQLite, giving the
    /// canonical order: text by bytes (`BINARY`, whatever the column's
    /// declared collation), UUID text lowercased (its byte order), BLOBs by
    /// bytes (SQLite compares them with `memcmp`).
    pub fn sqlite_order_term(self, column_sql: &str) -> String {
        match self {
            Self::Uuid => format!("lower({column_sql}) COLLATE BINARY"),
            Self::Text => format!("{column_sql} COLLATE BINARY"),
            _ => column_sql.to_string(),
        }
    }

    /// The `ORDER BY` term for a key column of this codec on PostgreSQL, giving
    /// the canonical order: text by bytes (`COLLATE "C"`), UUID and `bytea` by
    /// their bytes.
    pub fn postgres_order_term(self, column_sql: &str) -> String {
        match self {
            Self::Text => format!("{column_sql} COLLATE \"C\""),
            _ => column_sql.to_string(),
        }
    }
}

/// A value in the canonical form both sides compare and hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Canon {
    /// SQL NULL.
    Null,
    /// An integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
    /// A string.
    Text(String),
    /// A UUID.
    Uuid(uuid::Uuid),
    /// A JSON value, canonically serialized.
    Json(String),
    /// Bytes.
    Bytes(Vec<u8>),
    /// A timestamp, in microseconds since the epoch (UTC).
    Timestamp(i64),
    /// A double, by its bits.
    F64(u64),
    /// A single, by its bits.
    F32(u32),
}

impl Canon {
    fn tag(&self) -> u8 {
        match self {
            Self::Null => 0,
            Self::Int(_) => 1,
            Self::Bool(_) => 2,
            Self::Text(_) => 3,
            Self::Uuid(_) => 4,
            Self::Json(_) => 5,
            Self::Bytes(_) => 6,
            Self::Timestamp(_) => 7,
            Self::F64(_) => 8,
            Self::F32(_) => 9,
        }
    }

    /// Feed the value into a hash, unambiguously: a tag, then a
    /// length-prefixed payload.
    pub fn hash_into(&self, hasher: &mut Sha256) {
        hasher.update([self.tag()]);
        let payload: Vec<u8> = match self {
            Self::Null => Vec::new(),
            Self::Int(v) | Self::Timestamp(v) => v.to_be_bytes().to_vec(),
            Self::Bool(v) => vec![u8::from(*v)],
            Self::Text(v) | Self::Json(v) => v.as_bytes().to_vec(),
            Self::Uuid(v) => v.as_bytes().to_vec(),
            Self::Bytes(v) => v.clone(),
            Self::F64(v) => v.to_be_bytes().to_vec(),
            Self::F32(v) => v.to_be_bytes().to_vec(),
        };
        hasher.update((payload.len() as u64).to_be_bytes());
        hasher.update(payload);
    }

    /// The canonical order of key values (NULL first; integers by value; text
    /// and UUIDs by bytes). Only codecs that [`Codec::orders_as_key`] reach
    /// it with anything but NULL.
    pub fn key_cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Less,
            (_, Self::Null) => Ordering::Greater,
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Text(a), Self::Text(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Self::Uuid(a), Self::Uuid(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Self::Bytes(a), Self::Bytes(b)) => a.cmp(b),
            (a, b) => a.tag().cmp(&b.tag()),
        }
    }
}

/// Compare two keys column by column in the canonical order.
pub fn key_cmp(a: &[Canon], b: &[Canon]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let ordering = x.key_cmp(y);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    a.len().cmp(&b.len())
}

/// The content hash of one row: its values in column order.
pub fn row_hash(values: &[Canon]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for value in values {
        value.hash_into(&mut hasher);
    }
    hasher.finalize().into()
}

/// Why a value does not fit its column's codec.
pub type ValueError = String;

/// Serialize a JSON value canonically: object keys sorted by their bytes, no
/// whitespace. `jsonb` stores objects with its own key order and drops
/// whitespace (<https://www.postgresql.org/docs/17/datatype-json.html>), so the
/// SQLite text and the PostgreSQL value compare equal only in this form.
pub fn canonical_json(value: &serde_json::Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::String((*key).clone()).to_string());
                out.push(':');
                write_canonical_json(&map[*key], out);
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// Parse a SQLite timestamp text into microseconds since the epoch (UTC).
///
/// Accepted: RFC 3339 with an offset or `Z` (what the server writes), and
/// SQLite's own `YYYY-MM-DD HH:MM:SS[.fff]` with a space or `T` and no offset,
/// which is UTC (`CURRENT_TIMESTAMP`,
/// <https://www.sqlite.org/lang_datefunc.html>). Anything else is refused:
/// guessing a time zone would move the instant.
pub fn parse_sqlite_timestamp(text: &str) -> Result<i64, ValueError> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Ok(parsed.with_timezone(&Utc).timestamp_micros());
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Ok(Utc.from_utc_datetime(&naive).timestamp_micros());
        }
    }
    Err(format!(
        "`{text}` is not a timestamp the tool reads (RFC 3339, or YYYY-MM-DD HH:MM:SS[.fff] in UTC)"
    ))
}

/// The text a timestamp is written to SQLite as on `--reverse`: SQLite's own
/// format (`CURRENT_TIMESTAMP`'s, with a fraction only when there is one), so
/// it orders and compares with the values SQLite itself wrote.
pub fn format_sqlite_timestamp(micros: i64) -> Result<String, ValueError> {
    let instant = DateTime::<Utc>::from_timestamp_micros(micros)
        .ok_or_else(|| format!("{micros} µs is outside the representable range"))?;
    Ok(instant.format("%Y-%m-%d %H:%M:%S%.f").to_string())
}

/// Decode column `index` of a SQLite row through `codec`.
pub fn decode_sqlite(
    row: &sqlx::sqlite::SqliteRow,
    index: usize,
    codec: Codec,
) -> Result<Canon, ValueError> {
    let raw = row
        .try_get_raw(index)
        .map_err(|error| format!("cannot read the value: {error}"))?;
    if raw.is_null() {
        return Ok(Canon::Null);
    }
    // The storage class of this value (not the column's declared type).
    let class = raw.type_info().name().to_ascii_uppercase();
    let wrong = |expected: &str| format!("holds a {class} value where the column takes {expected}");
    match codec {
        Codec::Text => match class.as_str() {
            "TEXT" => Ok(Canon::Text(get::<String>(row, index)?)),
            _ => Err(wrong("TEXT")),
        },
        Codec::Int(width) => match class.as_str() {
            "INTEGER" => {
                let value = get::<i64>(row, index)?;
                check_width(value, width)?;
                Ok(Canon::Int(value))
            }
            _ => Err(wrong("INTEGER")),
        },
        Codec::Bool => match class.as_str() {
            "INTEGER" => match get::<i64>(row, index)? {
                0 => Ok(Canon::Bool(false)),
                1 => Ok(Canon::Bool(true)),
                other => Err(format!(
                    "holds {other} where the column is a boolean (0 or 1)"
                )),
            },
            _ => Err(wrong("INTEGER 0 or 1")),
        },
        Codec::Uuid => match class.as_str() {
            "TEXT" => {
                let text = get::<String>(row, index)?;
                uuid::Uuid::parse_str(&text)
                    .map(Canon::Uuid)
                    .map_err(|error| format!("`{text}` is not a UUID: {error}"))
            }
            _ => Err(wrong("TEXT (a UUID)")),
        },
        Codec::Json => match class.as_str() {
            "TEXT" => {
                let text = get::<String>(row, index)?;
                let value: serde_json::Value =
                    serde_json::from_str(&text).map_err(|error| format!("is not JSON: {error}"))?;
                Ok(Canon::Json(canonical_json(&value)))
            }
            _ => Err(wrong("TEXT (JSON)")),
        },
        Codec::Bytes => match class.as_str() {
            "BLOB" => Ok(Canon::Bytes(get::<Vec<u8>>(row, index)?)),
            _ => Err(wrong("BLOB")),
        },
        Codec::Timestamp => match class.as_str() {
            "TEXT" => Ok(Canon::Timestamp(parse_sqlite_timestamp(&get::<String>(
                row, index,
            )?)?)),
            _ => Err(wrong("TEXT (a timestamp)")),
        },
        // REAL affinity may store an integral value as an INTEGER.
        Codec::F64 => match class.as_str() {
            "REAL" => Ok(Canon::F64(get::<f64>(row, index)?.to_bits())),
            "INTEGER" => Ok(Canon::F64((get::<i64>(row, index)? as f64).to_bits())),
            _ => Err(wrong("REAL")),
        },
        Codec::F32 => match class.as_str() {
            "REAL" => Ok(Canon::F32((get::<f64>(row, index)? as f32).to_bits())),
            "INTEGER" => Ok(Canon::F32((get::<i64>(row, index)? as f32).to_bits())),
            _ => Err(wrong("REAL")),
        },
    }
}

fn get<'r, T>(row: &'r sqlx::sqlite::SqliteRow, index: usize) -> Result<T, ValueError>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get_unchecked::<T, _>(index)
        .map_err(|error| format!("cannot decode the value: {error}"))
}

fn check_width(value: i64, width: IntWidth) -> Result<(), ValueError> {
    let fits = match width {
        IntWidth::I64 => true,
        IntWidth::I32 => i32::try_from(value).is_ok(),
        IntWidth::I16 => i16::try_from(value).is_ok(),
    };
    if fits {
        Ok(())
    } else {
        Err(format!(
            "{value} does not fit the PostgreSQL column ({width:?})"
        ))
    }
}

/// Decode column `index` of a PostgreSQL row through `codec`.
pub fn decode_postgres(
    row: &sqlx::postgres::PgRow,
    index: usize,
    codec: Codec,
) -> Result<Canon, ValueError> {
    fn get<'r, T>(row: &'r sqlx::postgres::PgRow, index: usize) -> Result<Option<T>, ValueError>
    where
        T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
    {
        row.try_get::<Option<T>, _>(index)
            .map_err(|error| format!("cannot decode the value: {error}"))
    }
    let canon = match codec {
        Codec::Text => get::<String>(row, index)?.map(Canon::Text),
        Codec::Int(IntWidth::I64) => get::<i64>(row, index)?.map(Canon::Int),
        Codec::Int(IntWidth::I32) => get::<i32>(row, index)?.map(|v| Canon::Int(i64::from(v))),
        Codec::Int(IntWidth::I16) => get::<i16>(row, index)?.map(|v| Canon::Int(i64::from(v))),
        Codec::Bool => get::<bool>(row, index)?.map(Canon::Bool),
        Codec::Uuid => get::<uuid::Uuid>(row, index)?.map(Canon::Uuid),
        Codec::Json => {
            get::<serde_json::Value>(row, index)?.map(|v| Canon::Json(canonical_json(&v)))
        }
        Codec::Bytes => get::<Vec<u8>>(row, index)?.map(Canon::Bytes),
        Codec::Timestamp => {
            get::<DateTime<Utc>>(row, index)?.map(|v| Canon::Timestamp(v.timestamp_micros()))
        }
        Codec::F64 => get::<f64>(row, index)?.map(|v| Canon::F64(v.to_bits())),
        Codec::F32 => get::<f32>(row, index)?.map(|v| Canon::F32(v.to_bits())),
    };
    Ok(canon.unwrap_or(Canon::Null))
}

/// Bind a canonical value for a PostgreSQL column of `codec`, as the type the
/// column has, so that a NULL is a typed NULL and the server casts nothing.
pub fn bind_postgres<'q>(
    builder: &mut sqlx::query_builder::Separated<'_, 'q, sqlx::Postgres, &'static str>,
    value: &Canon,
    codec: Codec,
) -> Result<(), ValueError> {
    match (codec, value) {
        (Codec::Text, Canon::Text(v)) => builder.push_bind(v.clone()),
        (Codec::Text, Canon::Null) => builder.push_bind(Option::<String>::None),
        (Codec::Int(IntWidth::I64), Canon::Int(v)) => builder.push_bind(*v),
        (Codec::Int(IntWidth::I64), Canon::Null) => builder.push_bind(Option::<i64>::None),
        (Codec::Int(IntWidth::I32), Canon::Int(v)) => {
            builder.push_bind(i32::try_from(*v).map_err(|_| format!("{v} does not fit integer"))?)
        }
        (Codec::Int(IntWidth::I32), Canon::Null) => builder.push_bind(Option::<i32>::None),
        (Codec::Int(IntWidth::I16), Canon::Int(v)) => {
            builder.push_bind(i16::try_from(*v).map_err(|_| format!("{v} does not fit smallint"))?)
        }
        (Codec::Int(IntWidth::I16), Canon::Null) => builder.push_bind(Option::<i16>::None),
        (Codec::Bool, Canon::Bool(v)) => builder.push_bind(*v),
        (Codec::Bool, Canon::Null) => builder.push_bind(Option::<bool>::None),
        (Codec::Uuid, Canon::Uuid(v)) => builder.push_bind(*v),
        (Codec::Uuid, Canon::Null) => builder.push_bind(Option::<uuid::Uuid>::None),
        (Codec::Json, Canon::Json(v)) => {
            let value: serde_json::Value = serde_json::from_str(v)
                .map_err(|error| format!("canonical JSON did not parse: {error}"))?;
            builder.push_bind(sqlx::types::Json(value))
        }
        (Codec::Json, Canon::Null) => {
            builder.push_bind(Option::<sqlx::types::Json<serde_json::Value>>::None)
        }
        (Codec::Bytes, Canon::Bytes(v)) => builder.push_bind(v.clone()),
        (Codec::Bytes, Canon::Null) => builder.push_bind(Option::<Vec<u8>>::None),
        (Codec::Timestamp, Canon::Timestamp(v)) => builder.push_bind(
            DateTime::<Utc>::from_timestamp_micros(*v)
                .ok_or_else(|| format!("{v} µs is outside the representable range"))?,
        ),
        (Codec::Timestamp, Canon::Null) => builder.push_bind(Option::<DateTime<Utc>>::None),
        (Codec::F64, Canon::F64(v)) => builder.push_bind(f64::from_bits(*v)),
        (Codec::F64, Canon::Null) => builder.push_bind(Option::<f64>::None),
        (Codec::F32, Canon::F32(v)) => builder.push_bind(f32::from_bits(*v)),
        (Codec::F32, Canon::Null) => builder.push_bind(Option::<f32>::None),
        (codec, value) => return Err(format!("internal: {value:?} reached a {codec:?} column")),
    };
    Ok(())
}

/// Bind a canonical value for a SQLite column of `codec` (`--reverse`), in the
/// storage class SQLite itself uses for the column.
pub fn bind_sqlite<'q>(
    builder: &mut sqlx::query_builder::Separated<'_, 'q, sqlx::Sqlite, &'static str>,
    value: &Canon,
    codec: Codec,
) -> Result<(), ValueError> {
    match (codec, value) {
        (_, Canon::Null) => builder.push_bind(Option::<String>::None),
        (Codec::Text, Canon::Text(v)) => builder.push_bind(v.clone()),
        (Codec::Int(_), Canon::Int(v)) => builder.push_bind(*v),
        (Codec::Bool, Canon::Bool(v)) => builder.push_bind(i64::from(*v)),
        (Codec::Uuid, Canon::Uuid(v)) => builder.push_bind(v.hyphenated().to_string()),
        (Codec::Json, Canon::Json(v)) => builder.push_bind(v.clone()),
        (Codec::Bytes, Canon::Bytes(v)) => builder.push_bind(v.clone()),
        (Codec::Timestamp, Canon::Timestamp(v)) => builder.push_bind(format_sqlite_timestamp(*v)?),
        (Codec::F64, Canon::F64(v)) => builder.push_bind(f64::from_bits(*v)),
        (Codec::F32, Canon::F32(v)) => builder.push_bind(f64::from(f32::from_bits(*v))),
        (codec, value) => return Err(format!("internal: {value:?} reached a {codec:?} column")),
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_known_pair_has_a_codec_and_others_have_none() {
        assert_eq!(Codec::for_pair("text", "jsonb"), Some(Codec::Json));
        assert_eq!(Codec::for_pair("INTEGER", "boolean"), Some(Codec::Bool));
        assert_eq!(Codec::for_pair("TEXT", "integer"), None);
        assert_eq!(Codec::for_pair("NUMERIC", "numeric"), None);
    }

    #[test]
    fn json_canonical_form_ignores_key_order_and_whitespace() {
        let a: serde_json::Value =
            serde_json::from_str(r#"{"b": 1, "a": {"y": [1, 2], "x": null}}"#).unwrap();
        let b: serde_json::Value =
            serde_json::from_str(r#"{"a":{"x":null,"y":[1,2]},"b":1}"#).unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(canonical_json(&a), r#"{"a":{"x":null,"y":[1,2]},"b":1}"#);
    }

    #[test]
    fn sqlite_timestamps_in_both_forms_name_the_same_instant() {
        let spaced = parse_sqlite_timestamp("2026-12-01 10:15:00").unwrap();
        let rfc = parse_sqlite_timestamp("2026-12-01T12:15:00+02:00").unwrap();
        let zulu = parse_sqlite_timestamp("2026-12-01T10:15:00.000Z").unwrap();
        assert_eq!(spaced, rfc);
        assert_eq!(spaced, zulu);
        assert!(parse_sqlite_timestamp("yesterday").is_err());
        assert_eq!(
            format_sqlite_timestamp(spaced).unwrap(),
            "2026-12-01 10:15:00"
        );
        assert_eq!(
            parse_sqlite_timestamp(&format_sqlite_timestamp(spaced + 1).unwrap()).unwrap(),
            spaced + 1
        );
    }

    #[test]
    fn uuid_keys_order_by_bytes_whatever_their_case() {
        let lower =
            Canon::Uuid(uuid::Uuid::parse_str("0a000000-0000-0000-0000-000000000000").unwrap());
        let upper =
            Canon::Uuid(uuid::Uuid::parse_str("0B000000-0000-0000-0000-000000000000").unwrap());
        assert_eq!(lower.key_cmp(&upper), Ordering::Less);
    }

    #[test]
    fn hashes_separate_null_from_empty_text() {
        assert_ne!(
            row_hash(&[Canon::Null]),
            row_hash(&[Canon::Text(String::new())])
        );
        assert_ne!(
            row_hash(&[Canon::Text("ab".into()), Canon::Text("c".into())]),
            row_hash(&[Canon::Text("a".into()), Canon::Text("bc".into())])
        );
    }
}
