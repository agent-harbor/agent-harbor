// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! Configuration management commands
use anyhow::Result;
use clap::Subcommand;
use config_core::{load_all, paths};
use tempfile; // Atomic writes for config persistence
use toml_edit; // Lossless TOML editing (preserves comments/formatting)

#[derive(Subcommand)]
pub enum ConfigCommands {
    /// Show current configuration values
    Show {
        /// Show configuration for specific key
        key: Option<String>,
        /// Show origin information for each value
        #[arg(long)]
        show_origin: bool,
    },
    /// Get the value of a configuration key
    Get {
        /// Configuration key to get
        key: String,
    },
    /// Set a configuration value
    Set {
        /// Configuration key to set
        key: String,
        /// Value to set
        value: String,
        /// Scope to set the value in (user, repo, repo-user)
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// Explain where a configuration value comes from
    Explain {
        /// Configuration key to explain
        key: String,
    },
}

impl ConfigCommands {
    pub async fn run(self, global_config: Option<&str>, json: bool) -> Result<()> {
        match self {
            ConfigCommands::Show { key, show_origin } => {
                show_config(key.as_deref(), show_origin, global_config, json).await
            }
            ConfigCommands::Get { key } => get_config_value(&key, global_config, json).await,
            ConfigCommands::Set { key, value, scope } => {
                set_config_value(&key, &value, &scope, global_config, json).await
            }
            ConfigCommands::Explain { key } => explain_config(&key, global_config, json).await,
        }
    }
}

async fn show_config(
    key_filter: Option<&str>,
    show_origin: bool,
    config_file: Option<&str>,
    json: bool,
) -> Result<()> {
    let mut paths = paths::discover_paths(None); // TODO: Get repo root from context
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    if json {
        if let Some(filter) = key_filter {
            if let Some(value) = get_nested_value_json(&resolved.json, filter) {
                let mut obj = serde_json::Map::new();
                obj.insert("key".into(), serde_json::Value::String(filter.to_string()));
                obj.insert("value".into(), value);
                if show_origin {
                    if let Some(scope) = resolved.provenance.winner.get(filter) {
                        obj.insert(
                            "origin".into(),
                            serde_json::Value::String(format_scope(*scope).to_string()),
                        );
                    }
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::Value::Object(obj))?
                );
            } else {
                let obj = serde_json::json!({"error": true, "message": format!("Configuration key '{}' not found", filter)});
                println!("{}", serde_json::to_string_pretty(&obj)?);
                std::process::exit(1);
            }
        } else {
            // Output the entire resolved config as JSON
            println!("{}", serde_json::to_string_pretty(&resolved.json)?);
        }
    } else {
        println!("Configuration:");
        if let Some(filter) = key_filter {
            // Show specific key
            if let Some(value) = get_nested_value(&resolved.json, filter) {
                if show_origin {
                    if let Some(scope) = resolved.provenance.winner.get(filter) {
                        println!("{}={} (from {})", filter, value, format_scope(*scope));
                    } else {
                        println!("{}={}", filter, value);
                    }
                } else {
                    println!("{}={}", filter, value);
                }
            } else {
                println!("Configuration key '{}' not found", filter);
            }
        } else {
            // Show all configuration
            print_json_with_provenance(&resolved.json, "", show_origin, &resolved.provenance);
        }
    }

    Ok(())
}

async fn get_config_value(key: &str, config_file: Option<&str>, json: bool) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    if json {
        if let Some(value) = get_nested_value_json(&resolved.json, key) {
            let obj = serde_json::json!({"key": key, "value": value});
            println!("{}", serde_json::to_string_pretty(&obj)?);
        } else {
            let obj = serde_json::json!({"error": true, "message": format!("Configuration key '{}' not found", key)});
            println!("{}", serde_json::to_string_pretty(&obj)?);
            std::process::exit(1);
        }
    } else if let Some(value) = get_nested_value(&resolved.json, key) {
        println!("{}", value);
    } else {
        println!("Configuration key '{}' not found", key);
        std::process::exit(1);
    }

    Ok(())
}

async fn set_config_value(
    key: &str,
    value: &str,
    scope: &str,
    config_file: Option<&str>,
    json: bool,
) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    // Check if the key is enforced
    if resolved.provenance.enforced.contains(key) {
        let msg = format!(
            "Cannot set '{}': key is enforced by system configuration",
            key
        );
        if json {
            let obj = serde_json::json!({"error": true, "message": msg});
            println!("{}", serde_json::to_string_pretty(&obj)?);
            std::process::exit(1);
        }
        anyhow::bail!("{}", msg);
    }

    // Parse the value as JSON if it looks like a JSON literal, otherwise treat as string.
    // This allows `ah config set key true` to produce a TOML boolean and
    // `ah config set key '["a","b"]'` to produce an array.
    let json_value: serde_json::Value = serde_json::from_str(value)
        .unwrap_or_else(|_| serde_json::Value::String(value.to_string()));

    // Validate that the key+value combination is valid per schema
    let mut test_config = serde_json::json!({});
    config_core::merge::insert_dotted(&mut test_config, key, json_value.clone());

    if let Err(e) = config_core::loader::validate_against_schema(&test_config) {
        let msg = format!("Invalid configuration: {}", e);
        if json {
            let obj = serde_json::json!({"error": true, "message": msg});
            println!("{}", serde_json::to_string_pretty(&obj)?);
            std::process::exit(1);
        }
        anyhow::bail!("{}", msg);
    }

    // Determine the target config file based on scope
    let target_path = match scope {
        "user" => paths.user.clone(),
        "repo" => paths.repo.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "No repository config path found. Run from a repo directory or specify --repo."
            )
        })?,
        "repo-user" => paths.repo_user.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "No repo-user config path found. Run from a repo directory or specify --repo."
            )
        })?,
        other => anyhow::bail!(
            "Unknown scope '{}'. Valid scopes: user, repo, repo-user",
            other
        ),
    };

    // Write to config file using lossless TOML editing (toml_edit)
    write_config_value(&target_path, key, &json_value)?;

    if json {
        let obj = serde_json::json!({
            "key": key,
            "value": json_value,
            "scope": scope,
            "file": target_path.display().to_string(),
        });
        println!("{}", serde_json::to_string_pretty(&obj)?);
    } else {
        println!(
            "Set {}={} in {} scope ({})",
            key,
            value,
            scope,
            target_path.display()
        );
    }

    Ok(())
}

/// Write a configuration value to a TOML file, preserving existing formatting.
///
/// Uses `toml_edit` for lossless TOML manipulation — comments and whitespace
/// in the existing file are preserved. If the file does not exist it is
/// created together with any missing parent directories.
fn write_config_value(
    path: &std::path::Path,
    dotted_key: &str,
    value: &serde_json::Value,
) -> Result<()> {
    use std::io::Write;
    use toml_edit::DocumentMut;

    // Read existing file or start with empty document
    let contents = if path.exists() {
        std::fs::read_to_string(path)?
    } else {
        String::new()
    };

    let mut doc: DocumentMut = contents.parse::<DocumentMut>().map_err(|e| {
        anyhow::anyhow!(
            "Failed to parse existing config at {}: {}",
            path.display(),
            e
        )
    })?;

    // Split dotted key into segments and navigate/create the path
    let segments: Vec<&str> = dotted_key.split('.').collect();
    let toml_value = json_value_to_toml_item(value);

    apply_toml_segments(&mut doc, &segments, toml_value);

    // Ensure parent directories exist
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Write atomically via tempfile in the same directory
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(doc.to_string().as_bytes())?;
    tmp.persist(path)?;

    Ok(())
}

/// Navigate a `toml_edit::DocumentMut` by key segments and set the leaf value.
///
/// Intermediate tables are created on demand.
fn apply_toml_segments(
    doc: &mut toml_edit::DocumentMut,
    segments: &[&str],
    value: toml_edit::Item,
) {
    if segments.is_empty() {
        return;
    }

    if segments.len() == 1 {
        doc[segments[0]] = value;
        return;
    }

    // Ensure intermediate tables exist
    let mut table: &mut toml_edit::Item = &mut doc[segments[0]];
    if table.is_none() {
        *table = toml_edit::Item::Table(toml_edit::Table::new());
    }
    for seg in &segments[1..segments.len() - 1] {
        if table[seg].is_none() {
            table[seg] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        table = &mut table[seg];
    }
    let leaf = segments[segments.len() - 1];
    table[leaf] = value;
}

/// Convert a `serde_json::Value` to a `toml_edit::Item` for lossless insertion.
fn json_value_to_toml_item(value: &serde_json::Value) -> toml_edit::Item {
    match value {
        serde_json::Value::Bool(b) => toml_edit::value(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                toml_edit::value(i)
            } else if let Some(f) = n.as_f64() {
                toml_edit::value(f)
            } else {
                // Fallback: store as string representation
                toml_edit::value(n.to_string())
            }
        }
        serde_json::Value::String(s) => toml_edit::value(s.as_str()),
        serde_json::Value::Array(arr) => {
            let mut toml_arr = toml_edit::Array::new();
            for item in arr {
                match item {
                    serde_json::Value::Bool(b) => {
                        toml_arr.push(*b);
                    }
                    serde_json::Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            toml_arr.push(i);
                        } else if let Some(f) = n.as_f64() {
                            toml_arr.push(f);
                        }
                    }
                    serde_json::Value::String(s) => {
                        toml_arr.push(s.as_str());
                    }
                    _ => {
                        // Nested objects/arrays: serialize as string
                        toml_arr.push(item.to_string().as_str());
                    }
                }
            }
            toml_edit::value(toml_arr)
        }
        serde_json::Value::Object(_) => {
            // For objects, create an inline table
            let mut table = toml_edit::InlineTable::new();
            if let serde_json::Value::Object(map) = value {
                for (k, v) in map {
                    match v {
                        serde_json::Value::Bool(b) => {
                            table.insert(k, (*b).into());
                        }
                        serde_json::Value::Number(n) => {
                            if let Some(i) = n.as_i64() {
                                table.insert(k, i.into());
                            } else if let Some(f) = n.as_f64() {
                                table.insert(k, f.into());
                            }
                        }
                        serde_json::Value::String(s) => {
                            table.insert(k, s.as_str().into());
                        }
                        _ => {
                            table.insert(k, v.to_string().as_str().into());
                        }
                    }
                }
            }
            toml_edit::value(table)
        }
        serde_json::Value::Null => {
            // TOML has no null — store as empty string with a comment
            toml_edit::value("")
        }
    }
}

async fn explain_config(key: &str, config_file: Option<&str>, json: bool) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    if json {
        if let Some(scope) = resolved.provenance.winner.get(key) {
            let mut obj = serde_json::Map::new();
            obj.insert("key".into(), serde_json::Value::String(key.to_string()));
            obj.insert(
                "winning_scope".into(),
                serde_json::Value::String(format_scope(*scope).to_string()),
            );
            obj.insert(
                "enforced".into(),
                serde_json::Value::Bool(resolved.provenance.enforced.contains(key)),
            );
            if let Some(changes) = resolved.provenance.changes.get(key) {
                let history: Vec<serde_json::Value> = changes
                    .iter()
                    .map(|(s, v)| {
                        serde_json::json!({
                            "scope": format_scope(*s),
                            "value": v,
                        })
                    })
                    .collect();
                obj.insert("history".into(), serde_json::Value::Array(history));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::Value::Object(obj))?
            );
        } else {
            let obj = serde_json::json!({"error": true, "message": format!("Configuration key '{}' not found", key)});
            println!("{}", serde_json::to_string_pretty(&obj)?);
            std::process::exit(1);
        }
    } else if let Some(scope) = resolved.provenance.winner.get(key) {
        println!("Configuration key: {}", key);
        println!("Winning scope: {}", format_scope(*scope));

        if resolved.provenance.enforced.contains(key) {
            println!("Status: ENFORCED (cannot be overridden)");
        }

        if let Some(changes) = resolved.provenance.changes.get(key) {
            println!("Change history:");
            for (change_scope, value) in changes {
                println!("  {}: {}", format_scope(*change_scope), value);
            }
        }
    } else {
        println!("Configuration key '{}' not found", key);
    }

    Ok(())
}

fn get_nested_value(json: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = json;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(format!("{}", current))
}

/// Like `get_nested_value` but returns the raw `serde_json::Value` for JSON output.
fn get_nested_value_json(json: &serde_json::Value, path: &str) -> Option<serde_json::Value> {
    let mut current = json;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(current.clone())
}

fn print_json_with_provenance(
    json: &serde_json::Value,
    prefix: &str,
    show_origin: bool,
    provenance: &config_core::provenance::Provenance,
) {
    match json {
        serde_json::Value::Object(obj) => {
            for (key, value) in obj {
                let full_key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{}", prefix, key)
                };
                print_json_with_provenance(value, &full_key, show_origin, provenance);
            }
        }
        _ => {
            if show_origin {
                if let Some(scope) = provenance.winner.get(prefix) {
                    println!("{}={} (from {})", prefix, json, format_scope(*scope));
                } else {
                    println!("{}={}", prefix, json);
                }
            } else {
                println!("{}={}", prefix, json);
            }
        }
    }
}

fn format_scope(scope: config_core::Scope) -> &'static str {
    match scope {
        config_core::Scope::System => "system",
        config_core::Scope::User => "user",
        config_core::Scope::Repo => "repo",
        config_core::Scope::RepoUser => "repo-user",
        config_core::Scope::Env => "environment",
        config_core::Scope::CliConfig => "cli-config",

        config_core::Scope::Flags => "command-line",
    }
}
