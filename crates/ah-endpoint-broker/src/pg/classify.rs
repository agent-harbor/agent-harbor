// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Statement classification for the PostgreSQL broker.
//!
//! The broker relays a statement only when it can read it. The rules, in
//! the order they apply:
//!
//! 1. **The text must lex** ([`super::lexer`]), be valid UTF-8 and contain no
//!    NUL. Anything else is refused as `unparsable`.
//! 2. **One statement per message.** A `;` outside strings and comments that
//!    is followed by anything but whitespace and comments is refused as
//!    `multiple-statements`, so an allowed `SELECT` cannot carry a second
//!    statement behind it.
//! 3. **Read-only shapes.** A statement is read-only only when it starts with
//!    `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW` or `EXPLAIN` (whose own
//!    statement must be one of the first four), or is transaction control
//!    that cannot open a read-write transaction (`BEGIN`, `START
//!    TRANSACTION`, `COMMIT`, `END`, `ROLLBACK`, `ABORT`, `SAVEPOINT`,
//!    `RELEASE`, without `READ WRITE` and without two-phase commit). Every
//!    other statement may write or change session state (`SET`, `RESET`,
//!    `COPY`, `DO`, `CALL`, `PREPARE`, `EXECUTE`, `LISTEN`, DDL, …).
//! 4. **No write hidden in a read-only shape.** The words `INSERT`, `UPDATE`,
//!    `DELETE`, `MERGE`, `INTO` (`SELECT … INTO` creates a table), `SHARE`
//!    (row locks) and `WRITE` anywhere in the statement make it a write, so a
//!    data-modifying `WITH` and `FOR UPDATE` are caught. Quoted identifiers
//!    (`"delete"`) are names, not keywords, and do not count.
//! 5. **No side-effecting function.** A call of `set_config` (which could
//!    turn `default_transaction_read_only` off), `nextval`/`setval`, the
//!    large-object functions, `dblink*`, functions that run SQL text
//!    (`query_to_xml`, `cursor_to_xml`, `ts_stat`, `ts_rewrite`), and every
//!    `pg_*` function except a list of read-only catalog and size helpers
//!    (`pg_terminate_backend`, `pg_read_file`, `pg_sleep`, `pg_advisory_lock`,
//!    `pg_notify`, … are refused), is refused outright, schema-qualified or
//!    quoted or not.
//!
//! This classifier is the second guard, not the only one: the broker also
//! starts every upstream session of a read-only endpoint with
//! `default_transaction_read_only = on` (and checks it took effect), so the
//! server refuses a write the classifier missed. What neither guard covers
//! is a user-defined function the database lets a read-only role call that
//! itself reaches outside the transaction (through `dblink`, say); the
//! upstream role should hold only the privileges it needs.

use super::lexer::{Token, TokenKind, lex};
use crate::policy::{Classification, Operation};

/// Words that make a read-shaped statement a write wherever they appear.
const WRITE_WORDS: &[&str] = &[
    "insert", "update", "delete", "merge", "into", "share", "write",
];

/// The first words of read-only statements.
const READ_STATEMENTS: &[&str] = &["select", "with", "values", "table", "show", "explain"];

/// The statements `EXPLAIN` may wrap and stay read-only.
const EXPLAINABLE: &[&str] = &["select", "with", "values", "table"];

/// Transaction control that cannot write.
const TRANSACTION_CONTROL: &[&str] = &[
    "begin",
    "start",
    "commit",
    "end",
    "rollback",
    "abort",
    "savepoint",
    "release",
];

/// Functions refused by name.
const REFUSED_FUNCTIONS: &[&str] = &[
    "set_config",
    "nextval",
    "setval",
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "ts_stat",
    "ts_rewrite",
    "lowrite",
    "loread",
    "gin_clean_pending_list",
    "brin_summarize_new_values",
    "brin_summarize_range",
    "brin_desummarize_range",
];

/// Function name prefixes refused, except for [`READ_ONLY_PG_FUNCTIONS`].
const REFUSED_PREFIXES: &[&str] = &["pg_", "lo_", "dblink", "binary_upgrade_", "postgres_fdw"];

/// `pg_*` functions that only read the catalog or report sizes, which
/// clients (psql's `\d` family among them) call routinely.
const READ_ONLY_PG_FUNCTIONS: &[&str] = &[
    "pg_typeof",
    "pg_size_pretty",
    "pg_size_bytes",
    "pg_column_size",
    "pg_column_compression",
    "pg_relation_size",
    "pg_table_size",
    "pg_indexes_size",
    "pg_total_relation_size",
    "pg_database_size",
    "pg_tablespace_size",
    "pg_tablespace_location",
    "pg_relation_filenode",
    "pg_relation_filepath",
    "pg_get_viewdef",
    "pg_get_functiondef",
    "pg_get_function_arguments",
    "pg_get_function_identity_arguments",
    "pg_get_function_result",
    "pg_get_function_arg_default",
    "pg_get_function_sqlbody",
    "pg_get_indexdef",
    "pg_get_constraintdef",
    "pg_get_triggerdef",
    "pg_get_ruledef",
    "pg_get_expr",
    "pg_get_keywords",
    "pg_get_userbyid",
    "pg_get_serial_sequence",
    "pg_get_statisticsobjdef",
    "pg_get_statisticsobjdef_columns",
    "pg_get_statisticsobjdef_expressions",
    "pg_get_partkeydef",
    "pg_get_partition_constraintdef",
    "pg_get_publication_tables",
    "pg_get_object_address",
    "pg_identify_object",
    "pg_identify_object_as_address",
    "pg_describe_object",
    "pg_table_is_visible",
    "pg_type_is_visible",
    "pg_function_is_visible",
    "pg_operator_is_visible",
    "pg_opclass_is_visible",
    "pg_opfamily_is_visible",
    "pg_collation_is_visible",
    "pg_conversion_is_visible",
    "pg_statistics_obj_is_visible",
    "pg_ts_config_is_visible",
    "pg_ts_dict_is_visible",
    "pg_ts_parser_is_visible",
    "pg_ts_template_is_visible",
    "pg_has_role",
    "pg_encoding_to_char",
    "pg_char_to_encoding",
    "pg_client_encoding",
    "pg_backend_pid",
    "pg_postmaster_start_time",
    "pg_conf_load_time",
    "pg_is_in_recovery",
    "pg_jit_available",
    "pg_my_temp_schema",
    "pg_is_other_temp_schema",
    "pg_input_is_valid",
    "pg_input_error_info",
    "pg_index_has_property",
    "pg_index_column_has_property",
    "pg_indexam_has_property",
    "pg_options_to_table",
    "pg_partition_tree",
    "pg_partition_ancestors",
    "pg_partition_root",
    "pg_sequence_parameters",
    "pg_xact_commit_timestamp",
    "pg_last_committed_xact",
    "pg_relation_is_publishable",
    "pg_get_replica_identity_index",
    "pg_settings_get_flags",
];

/// What the broker made of one message's SQL text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedSql {
    pub operation: Operation,
    /// Whether the text holds no statement at all (only whitespace and
    /// comments); the server answers it with `EmptyQueryResponse`.
    pub empty: bool,
}

fn refused(
    canonical: String,
    shape: String,
    reason: &'static str,
    detail: impl Into<String>,
) -> ClassifiedSql {
    ClassifiedSql {
        operation: Operation {
            canonical,
            shape,
            classification: Classification::Refused {
                reason,
                detail: detail.into(),
            },
        },
        empty: false,
    }
}

/// Classify the SQL text of a simple query or a `Parse` message.
pub fn classify(sql: &str) -> ClassifiedSql {
    if sql.contains('\0') {
        return refused(
            String::new(),
            String::new(),
            "unparsable",
            "the statement contains a NUL byte",
        );
    }
    let tokens = match lex(sql) {
        Ok(tokens) => tokens,
        Err(error) => {
            return refused(
                String::new(),
                String::new(),
                "unparsable",
                format!(
                    "the broker could not read the statement ({}), so it was not sent",
                    error.0
                ),
            );
        }
    };
    // Split on `;` and keep the non-empty statements.
    let mut statements: Vec<&[Token]> = Vec::new();
    let mut begin = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Punct(";") {
            if index > begin {
                statements.push(&tokens[begin..index]);
            }
            begin = index + 1;
        }
    }
    if begin < tokens.len() {
        statements.push(&tokens[begin..]);
    }
    let canonical = canonical_text(sql, &tokens, false);
    let shape = canonical_text(sql, &tokens, true);
    match statements.as_slice() {
        [] => ClassifiedSql {
            operation: Operation {
                canonical,
                shape,
                classification: Classification::ReadOnly,
            },
            empty: true,
        },
        [statement] => ClassifiedSql {
            operation: Operation {
                canonical,
                shape,
                classification: classify_statement(statement),
            },
            empty: false,
        },
        _ => refused(
            canonical,
            shape,
            "multiple-statements",
            "the message holds more than one statement; send one statement at a time",
        ),
    }
}

/// The statement's text with comments removed, whitespace collapsed to one
/// space and a trailing `;` dropped: what the allowlist matches and an
/// approver sees. With `literals_masked`, every string, number and
/// parameter is `?` (the shape an audit record carries).
fn canonical_text(sql: &str, tokens: &[Token], literals_masked: bool) -> String {
    let mut out = String::new();
    let mut previous_end: Option<usize> = None;
    let significant: Vec<&Token> = {
        let mut list: Vec<&Token> = tokens.iter().collect();
        while list.last().is_some_and(|t| t.kind == TokenKind::Punct(";")) {
            list.pop();
        }
        list
    };
    for token in significant {
        if let Some(end) = previous_end {
            if token.start > end {
                out.push(' ');
            }
        }
        let masked = literals_masked
            && matches!(
                token.kind,
                TokenKind::String | TokenKind::Number | TokenKind::Param
            );
        if masked {
            out.push('?');
        } else {
            out.push_str(&sql[token.start..token.end]);
        }
        previous_end = Some(token.end);
    }
    out
}

fn word(token: &Token) -> Option<&str> {
    match &token.kind {
        TokenKind::Word(word) => Some(word.as_str()),
        _ => None,
    }
}

/// A function name, for an identifier followed by `(`.
fn function_name(token: &Token) -> Option<String> {
    match &token.kind {
        TokenKind::Word(word) => Some(word.clone()),
        // A quoted name is case-sensitive to the server, so `"SET_CONFIG"`
        // is another function; comparing case-insensitively refuses it too,
        // which is the safe side.
        TokenKind::QuotedIdent(name) => Some(name.to_ascii_lowercase()),
        _ => None,
    }
}

fn refused_function(name: &str) -> bool {
    if REFUSED_FUNCTIONS.contains(&name) {
        return true;
    }
    REFUSED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        && !READ_ONLY_PG_FUNCTIONS.contains(&name)
}

fn classify_statement(tokens: &[Token]) -> Classification {
    // A statement may be wrapped in parentheses: `(SELECT 1)`.
    let first = tokens.iter().find(|token| token.kind != TokenKind::Punct("("));
    let Some(first_word) = first.and_then(word) else {
        return Classification::Refused {
            reason: "unparsable",
            detail: "the statement does not start with a keyword".to_string(),
        };
    };
    // Rule 5 first: a refused function is refused whatever the statement.
    for (index, token) in tokens.iter().enumerate() {
        if tokens.get(index + 1).is_some_and(|next| next.kind == TokenKind::Punct("(")) {
            if let Some(name) = function_name(token) {
                if refused_function(&name) {
                    return Classification::Refused {
                        reason: "refused-function",
                        detail: format!(
                            "the function {name} can change state or reach outside the \
                             session, so the broker does not send it"
                        ),
                    };
                }
            }
        }
    }
    let words: Vec<&str> = tokens.iter().filter_map(word).collect();
    if TRANSACTION_CONTROL.contains(&first_word) {
        if words.contains(&"write") {
            return Classification::MayWrite {
                reason: "read-write-transaction",
                detail: "the statement opens a read-write transaction".to_string(),
            };
        }
        if words.contains(&"prepared")
            || (first_word == "start" && words.get(1) != Some(&"transaction"))
        {
            return Classification::MayWrite {
                reason: "statement-may-write",
                detail: format!(
                    "{} is not plain transaction control",
                    first_word.to_uppercase()
                ),
            };
        }
        return Classification::ReadOnly;
    }
    if !READ_STATEMENTS.contains(&first_word) {
        return Classification::MayWrite {
            reason: "statement-may-write",
            detail: format!(
                "{} statements may write or change session state",
                first_word.to_uppercase()
            ),
        };
    }
    if let Some(hit) = words.iter().find(|word| WRITE_WORDS.contains(word)) {
        return Classification::MayWrite {
            reason: "statement-may-write",
            detail: format!("the statement contains {}", hit.to_uppercase()),
        };
    }
    if first_word == "explain" {
        // EXPLAIN [ ( options ) ] [ ANALYZE ] [ VERBOSE ] statement: skip the
        // options and find the explained statement's first word.
        let mut rest = tokens
            .iter()
            .skip_while(|token| word(token) != Some("explain"))
            .skip(1)
            .peekable();
        if rest.peek().is_some_and(|token| token.kind == TokenKind::Punct("(")) {
            let mut depth = 0usize;
            for token in rest.by_ref() {
                match token.kind {
                    TokenKind::Punct("(") => depth += 1,
                    TokenKind::Punct(")") => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let inner = rest
            .filter(|token| token.kind != TokenKind::Punct("("))
            .filter_map(word)
            .find(|word| !matches!(*word, "analyze" | "analyse" | "verbose"));
        if !inner.is_some_and(|inner| EXPLAINABLE.contains(&inner)) {
            return Classification::MayWrite {
                reason: "statement-may-write",
                detail: "EXPLAIN of a statement other than a query may execute it".to_string(),
            };
        }
    }
    Classification::ReadOnly
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(sql: &str) -> Option<&'static str> {
        match classify(sql).operation.classification {
            Classification::ReadOnly => None,
            Classification::Opaque => Some("opaque"),
            Classification::MayWrite { reason, .. } | Classification::Refused { reason, .. } => {
                Some(reason)
            }
        }
    }

    #[test]
    fn read_shapes_are_read_only() {
        for sql in [
            "SELECT 1",
            "select * from t where x = 'a;b' -- trailing ; comment",
            "SELECT 1;",
            "SELECT 1;  /* nothing */ ;",
            "(SELECT 1)",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "VALUES (1), (2)",
            "TABLE t",
            "SHOW search_path",
            "EXPLAIN SELECT 1",
            "EXPLAIN (ANALYZE, FORMAT JSON) SELECT * FROM t",
            "EXPLAIN ANALYZE VERBOSE WITH x AS (SELECT 1) SELECT 1",
            "SELECT pg_catalog.pg_get_userbyid(1), pg_size_pretty(pg_table_size('t'))",
            "SELECT \"update\" FROM t",
            "SELECT * FROM t FETCH FIRST 3 ROWS ONLY",
            "BEGIN",
            "BEGIN ISOLATION LEVEL SERIALIZABLE, READ ONLY",
            "START TRANSACTION READ ONLY",
            "COMMIT",
            "ROLLBACK",
            "SELECT $1::int",
        ] {
            assert_eq!(reason(sql), None, "{sql}");
        }
        assert!(classify("  -- only a comment\n").empty);
        assert!(classify("").empty);
    }

    #[test]
    fn writes_and_state_changes_are_not_read_only() {
        for sql in [
            "UPDATE t SET x = 1",
            "INSERT INTO t VALUES (1)",
            "DELETE FROM t",
            "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT * INTO new_table FROM t",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t FOR SHARE",
            "SELECT * FROM t FOR NO KEY UPDATE",
            "SET default_transaction_read_only = off",
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
            "RESET ALL",
            "BEGIN READ WRITE",
            "START TRANSACTION READ WRITE",
            "COMMIT PREPARED 'x'",
            "COPY t TO PROGRAM 'id'",
            "COPY (SELECT 1) TO STDOUT",
            "COPY t FROM STDIN",
            "DO $$ BEGIN PERFORM 1; END $$",
            "CALL p()",
            "PREPARE p AS SELECT 1",
            "EXECUTE p",
            "EXPLAIN ANALYZE DELETE FROM t",
            "EXPLAIN (ANALYZE) CREATE TABLE x AS SELECT 1",
            "EXPLAIN EXECUTE p",
            "LISTEN ch",
            "NOTIFY ch",
            "CREATE TABLE t (x int)",
            "DROP TABLE t",
            "TRUNCATE t",
            "VACUUM",
            "LOCK TABLE t",
            "DECLARE c CURSOR FOR SELECT 1",
            "ALTER ROLE r SET default_transaction_read_only = off",
            "GRANT ALL ON t TO PUBLIC",
            "SELECT 1 /* nested /* comment */ still */ UNION SELECT 2 INTO x",
        ] {
            assert!(reason(sql).is_some(), "{sql} passed as read-only");
        }
    }

    #[test]
    fn side_effecting_functions_are_refused_however_they_are_spelled() {
        for sql in [
            "SELECT set_config('default_transaction_read_only', 'off', false)",
            "SELECT pg_catalog.set_config('transaction_read_only', 'off', true)",
            "SELECT \"set_config\"('a', 'b', false)",
            "SELECT \"SET_CONFIG\"('a', 'b', false)",
            "SELECT pg_terminate_backend(1)",
            "SELECT pg_cancel_backend(1)",
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT pg_ls_dir('.')",
            "SELECT pg_sleep(100)",
            "SELECT pg_advisory_lock(1)",
            "SELECT pg_notify('c', 'x')",
            "SELECT pg_reload_conf()",
            "SELECT lo_export(1, '/tmp/x')",
            "SELECT lo_import('/etc/passwd')",
            "SELECT dblink_exec('dbname=x', 'DELETE FROM t')",
            "SELECT * FROM dblink('dbname=x', 'SELECT 1') AS t(x int)",
            "SELECT nextval('s')",
            "SELECT setval('s', 1)",
            "SELECT query_to_xml('DELETE FROM t RETURNING 1', true, true, '')",
            "SELECT * FROM ts_stat('SELECT v FROM t')",
            "SELECT 1 WHERE pg_catalog . pg_sleep ( 1 ) IS NULL",
        ] {
            assert_eq!(reason(sql), Some("refused-function"), "{sql}");
        }
    }

    #[test]
    fn several_statements_and_unreadable_text_are_refused() {
        for sql in [
            "SELECT 1; DELETE FROM t",
            "SELECT 1;DELETE FROM t",
            "SELECT 'x'; SELECT 2",
            "SELECT $$ $$; DROP TABLE t",
            "SELECT 1; SET default_transaction_read_only = off",
        ] {
            assert_eq!(reason(sql), Some("multiple-statements"), "{sql}");
        }
        for sql in [
            "SELECT 'unterminated",
            "SELECT 1 /* unterminated",
            "SELECT $q$ unterminated",
            "SELECT \\copy",
            "SELECT 1into x",
            "SELECT \"\"",
            "SELECT 1\0; DELETE FROM t",
            "; ; 42",
        ] {
            assert_eq!(reason(sql), Some("unparsable"), "{sql}");
        }
    }

    #[test]
    fn canonical_text_drops_comments_and_masks_literals_in_the_shape() {
        let classified =
            classify("SELECT  id /* c */ FROM t\n WHERE name = 'secret-value' AND n = 42 ;");
        assert_eq!(
            classified.operation.canonical,
            "SELECT id FROM t WHERE name = 'secret-value' AND n = 42"
        );
        assert_eq!(
            classified.operation.shape,
            "SELECT id FROM t WHERE name = ? AND n = ?"
        );
        assert!(!classified.operation.shape.contains("secret-value"));
        assert_eq!(
            classify("SELECT count(*) FROM t").operation.canonical,
            "SELECT count(*) FROM t"
        );
    }
}
