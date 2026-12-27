// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Environment variable overlay functionality

use anyhow::Result;
use serde_json::Value as J;

/// Create JSON overlay from AH_* environment variables
pub fn env_overlay() -> Result<J> {
    // Use config-rs to get AH_* with AH_REMOTE_SERVER -> "remote-server"
    let built = config::Config::builder()
        .add_source(config::Environment::with_prefix("AH").convert_case(config::Case::Kebab))
        .build()?;

    // Deserialize to JSON; this creates nested structures, but we need flat keys
    let nested = built.try_deserialize::<serde_json::Map<String, J>>()?;

    // Flatten the nested structure to match TOML flat keys
    let mut flat = serde_json::Map::new();
    flatten_keys(&nested, &mut flat, String::new());
    drop_launch_only_keys(&mut flat);

    Ok(J::Object(flat))
}

/// The flat keys `AH_*` variables would produce that belong to another
/// table, and that the environment layer therefore must not carry.
///
/// `AH_SANDBOX_PROFILE` becomes `sandbox-profile`, which is the deprecated
/// `[[sandbox-profile]]` list: merged over the file layers it would replace
/// their list with a string. The variable selects a sandbox profile, and the
/// launching commands read it, with the other documented `AH_SANDBOX_*`
/// variables, into their sandbox request (`specs/Sandboxing/Sandbox-Spec.md`
/// § Reduction at the edge, step 1; `Sandbox-Profile-Catalog.md` §
/// Configuration representation).
///
/// `AH_MONITORING` becomes `monitoring`, the name of a table: the launcher
/// tells its agent with it whether the session is monitored.
pub const ENV_KEYS_READ_BY_LAUNCHERS: &[&str] = &["sandbox-profile", "monitoring"];

fn drop_launch_only_keys(flat: &mut serde_json::Map<String, J>) {
    for key in ENV_KEYS_READ_BY_LAUNCHERS {
        flat.remove(*key);
    }
}

/// Recursively flatten nested JSON structures into dotted keys
fn flatten_keys(
    nested: &serde_json::Map<String, J>,
    flat: &mut serde_json::Map<String, J>,
    prefix: String,
) {
    for (key, value) in nested {
        let new_key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{}.{}", prefix, key)
        };

        match value {
            J::Object(obj) => flatten_keys(obj, flat, new_key),
            _ => {
                flat.insert(new_key, value.clone());
            }
        }
    }
}

/// Create JSON overlay from CLI flag key=value pairs
pub fn flags_overlay(kv_pairs: &[(&str, &str)]) -> J {
    let mut root = serde_json::json!({});
    for (k, v) in kv_pairs {
        crate::merge::insert_dotted(&mut root, k, serde_json::Value::String(v.to_string()));
    }
    root
}
