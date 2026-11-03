// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `config_core::cli_value` over the **runtime** configuration schema: the
//! types `ah config set` reads for real keys, and the values it writes.

mod support;

use config_core::cli_value::{CliValueError, KeyShape, ValueType, key_shape, typed_cli_value};
use serde_json::json;
use support::logged;

fn typed(types: &[ValueType]) -> KeyShape {
    KeyShape::Typed(types.iter().copied().collect())
}

#[test]
fn real_keys_have_their_schema_types() {
    logged("real_keys_have_their_schema_types", |log| {
        for (key, expected) in [
            ("plugin-host.memory-max-bytes", typed(&[ValueType::Integer])),
            ("plugin-host.max-crashes", typed(&[ValueType::Integer])),
            ("plugin-host", typed(&[ValueType::Object])),
            ("experimental.plugins", typed(&[ValueType::Boolean])),
            ("sandbox.allow-network", typed(&[ValueType::Boolean])),
            ("enforced", typed(&[ValueType::Array])),
            ("editor", typed(&[ValueType::String])),
            ("repo.init.vcs", typed(&[ValueType::String])),
            // Keys the root admits without describing them.
            ("ui_broker.mode", KeyShape::Undescribed),
            ("daemon.accept-remote-tasks", KeyShape::Undescribed),
            ("plugin-host.no-such-knob", KeyShape::Undescribed),
        ] {
            let shape = key_shape(key);
            ensure_eq!(log, shape, expected, "{key}");
        }
        Ok(())
    });
}

#[test]
fn values_are_written_as_the_key_s_type_and_validated() {
    logged(
        "values_are_written_as_the_key_s_type_and_validated",
        |log| {
            for (key, raw, expected) in [
                ("plugin-host.memory-max-bytes", "67108864", json!(67108864)),
                (
                    "plugin-host.memory-max-bytes",
                    "67_108_864",
                    json!(67108864),
                ),
                ("experimental.plugins", "false", json!(false)),
                ("enforced", "[\"a\", \"b.c\"]", json!(["a", "b.c"])),
                ("editor", "42", json!("42")),
                ("editor", "vim -f", json!("vim -f")),
                ("ui_broker.mode", "read-only", json!("read-only")),
                ("ui_broker.count", "5", json!("5")),
            ] {
                let value = typed_cli_value(key, raw);
                ensure_eq!(log, value, Ok(expected), "{key} {raw:?}");
            }

            let wrong = |key: &str, expected: &[ValueType]| CliValueError::WrongType {
                key: key.to_owned(),
                expected: expected.to_vec(),
            };
            for (key, raw, expected) in [
                (
                    "plugin-host.memory-max-bytes",
                    "64MiB",
                    wrong("plugin-host.memory-max-bytes", &[ValueType::Integer]),
                ),
                (
                    "plugin-host.memory-max-bytes",
                    "true",
                    wrong("plugin-host.memory-max-bytes", &[ValueType::Integer]),
                ),
                (
                    "experimental.plugins",
                    "1",
                    wrong("experimental.plugins", &[ValueType::Boolean]),
                ),
                ("enforced", "a", wrong("enforced", &[ValueType::Array])),
                (
                    "plugin-host",
                    "1",
                    wrong("plugin-host", &[ValueType::Object]),
                ),
            ] {
                let value = typed_cli_value(key, raw);
                ensure_eq!(log, value, Err(expected), "{key} {raw:?}");
            }

            // The schema's own constraints still apply to a well-typed value.
            for (key, raw) in [
                ("plugin-host.memory-max-bytes", "1"),
                ("plugin-host.max-crashes", "0"),
                ("enforced", "[1]"),
                ("repo.init.vcs", "not-a-vcs"),
            ] {
                let value = typed_cli_value(key, raw);
                log.line(format!("{key} {raw:?} -> {value:?}"));
                ensure!(
                    log,
                    matches!(&value, Err(CliValueError::Schema { key: k, .. }) if k == key),
                    "{key} {raw:?} fails schema validation: {value:?}"
                );
            }
            Ok(())
        },
    );
}
