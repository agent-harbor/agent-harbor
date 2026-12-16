// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an `ah config set` refusal says a key accepts is read from the schema,
//! and a range quotes the bounds **the schema states** (`specs/Configuration.md`
//! § "Typed values on the command line": "a range reads `it takes an integer
//! from <min> to <max>`"; `config_core::cli_value::describe_accepted_in`).
//!
//! schemars states integer bounds as floats (`68719476736.0`), so a bound is
//! written as an integral number without a fraction; and it is the schema's
//! number whatever its magnitude: a bound outside the range of a 64-bit signed
//! integer (a `u64` maximum, say) is quoted as stated, not replaced by the
//! nearest value an `i64` can hold, which would tell the user a range the
//! schema does not have.

mod support;

use config_core::cli_value::describe_accepted_in;
use serde_json::json;
use support::logged;

/// A range refusal quotes each integral bound as the schema states it, including bounds beyond the 64-bit signed range.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#typed-values-on-the-command-line
#[test]
fn a_range_refusal_quotes_the_schema_bounds_at_any_magnitude() {
    logged(
        "a_range_refusal_quotes_the_schema_bounds_at_any_magnitude",
        |log| {
            let schema = json!({
                "type": "object",
                "properties": {
                    // The shape schemars emits for a bounded integer field.
                    "bytes": {
                        "type": ["integer", "null"],
                        "format": "uint64",
                        "minimum": 0.0,
                        "maximum": 68719476736.0
                    },
                    // A maximum only an unsigned 64-bit integer can reach.
                    "huge": { "type": "integer", "minimum": 0.0, "maximum": 1e19 },
                    // And a minimum below every signed 64-bit integer.
                    "deep": { "type": "integer", "minimum": -1e19, "maximum": -1.0 },
                    // One-sided bounds of the same magnitude.
                    "floor": { "type": "integer", "minimum": 1e19 },
                    "ceiling": { "type": "number", "exclusiveMaximum": 1e19 },
                }
            });
            for (key, expected) in [
                // The everyday case: an integral float bound reads as an integer.
                ("bytes", "an integer from 0 to 68719476736"),
                ("huge", "an integer from 0 to 10000000000000000000"),
                ("deep", "an integer from -10000000000000000000 to -1"),
                ("floor", "an integer of at least 10000000000000000000"),
                ("ceiling", "a number less than 10000000000000000000"),
            ] {
                let described = describe_accepted_in(&schema, key);
                ensure_eq!(log, described.as_str(), expected, "{key}");
            }
            Ok(())
        },
    );
}
