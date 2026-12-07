// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extension-crate half of a wrapped upstream MCP server
//! (`specs/Department-SaaS-Connectors.md`, "Surface 3: wrapped upstream MCP
//! servers"): the map from the vendor's own tool names to operations, and the
//! digest that pins the server's tool list.
//!
//! The agent keeps seeing the vendor's names; the gateway maps each to an
//! operation of `[connector_policy]` internally, hides and refuses every upstream
//! tool no `[[gate_mcp_tools]]` entry maps, and compares the server's
//! `tools/list` answer with the pin. This module is pure so the gateway, the
//! installer and the tests share one definition of each.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::schema::ExtensionManifest;

/// The prefix of a [`tools_digest`].
const DIGEST_PREFIX: &str = "sha256:";

/// Whether `text` is a well-formed `tools_digest`: `sha256:` and 64 lowercase
/// hex digits.
pub fn is_tools_digest(text: &str) -> bool {
    text.strip_prefix(DIGEST_PREFIX).is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// One mapped upstream tool.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MappedTool {
    operation: String,
    schema_digest: Option<String>,
}

/// The map from a wrapped server's upstream tool names to operations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolMap {
    by_upstream: HashMap<String, MappedTool>,
    /// The server's `tools_digest` pin, when it has one.
    pin: Option<String>,
}

/// Why the gateway holds an upstream tool back after the server's list drifted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DriftKind {
    /// A mapped tool whose live name and input schema no longer match what the
    /// Extension's author classified.
    Changed,
    /// A tool no entry maps, listed while the server's list differs from the pin.
    New,
}

/// A tool held back because of drift.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Drift {
    /// The vendor's tool name.
    pub tool: String,
    /// Why it is held back.
    pub kind: DriftKind,
}

/// What the gateway does with a server's live `tools/list` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assessment {
    /// The tools that stay visible and callable, with their operation.
    allowed: BTreeMap<String, String>,
    /// The tools held back (hidden, refused and reported once) because the list
    /// drifted, in name order. An unmapped tool of an unchanged list is hidden
    /// too but is not drift.
    pub drift: Vec<Drift>,
}

impl Assessment {
    /// The operation of `tool` when it may be listed and called, else `None`.
    pub fn operation(&self, tool: &str) -> Option<&str> {
        self.allowed.get(tool).map(String::as_str)
    }

    /// The tools that stay visible and callable, in name order.
    pub fn allowed_tools(&self) -> impl Iterator<Item = &str> {
        self.allowed.keys().map(String::as_str)
    }
}

impl ToolMap {
    /// The map of `server` from the `[[gate_mcp_tools]]` entries of `manifest`
    /// that name it. A server no entry names has an empty map.
    pub fn for_server(manifest: &ExtensionManifest, server: &str) -> Self {
        Self {
            by_upstream: manifest
                .gate_mcp_tools
                .iter()
                .filter(|tool| tool.server == server)
                .map(|tool| {
                    (
                        tool.upstream.clone(),
                        MappedTool {
                            operation: tool.operation.clone(),
                            schema_digest: tool.schema_digest.clone(),
                        },
                    )
                })
                .collect(),
            pin: manifest
                .mcp_servers
                .iter()
                .find(|entry| entry.name == server)
                .and_then(|entry| entry.tools_digest.clone()),
        }
    }

    /// The operation the vendor's tool `upstream` is, matched exactly, or
    /// `None` when no entry maps it (the gateway then hides and refuses it).
    /// This ignores drift; [`ToolMap::assess`] is what the gateway applies.
    pub fn operation(&self, upstream: &str) -> Option<&str> {
        self.by_upstream.get(upstream).map(|tool| tool.operation.as_str())
    }

    /// The vendor's tool name for `operation`, as an approved call replays it.
    ///
    /// `Ok(None)` when no entry maps the operation (the caller refuses the
    /// replay); an error when two upstream tools map the same operation, because
    /// the vendor's tool the approval meant cannot then be told.
    pub fn upstream_for(&self, operation: &str) -> Result<Option<&str>, String> {
        let mut found = self
            .by_upstream
            .iter()
            .filter(|(_, tool)| tool.operation == operation)
            .map(|(upstream, _)| upstream.as_str());
        match (found.next(), found.next()) {
            (Some(first), Some(second)) => Err(format!(
                "operation '{operation}' is mapped by two upstream tools ('{first}' and '{second}')"
            )),
            (found, _) => Ok(found),
        }
    }

    /// How many upstream tools the map names.
    pub fn len(&self) -> usize {
        self.by_upstream.len()
    }

    /// Whether the map names no tool.
    pub fn is_empty(&self) -> bool {
        self.by_upstream.is_empty()
    }

    /// Decide what the gateway shows and permits of the server's live `tools`.
    ///
    /// A mapped tool with a `schema_digest` is trusted exactly when its live
    /// digest equals it, whatever the rest of the list does. A mapped tool without
    /// one is trusted when the list as a whole matches the pin, or when the server
    /// has no pin; once the list differs from the pin it cannot be vouched for and
    /// is held back as `Changed`. A tool no entry maps is never allowed; it is
    /// reported as `New` only when the list differs from the pin (and so may hold
    /// tools the author never saw). Unchanged tools keep working, so one vendor
    /// release does not take the whole connector down. Refused when a tool has no
    /// string `name` or a name is listed twice, as [`tools_digest`] is.
    pub fn assess(&self, tools: &[Value]) -> Result<Assessment, String> {
        let list_digest = tools_digest(tools)?;
        let list_drifted = self.pin.as_deref().is_some_and(|pin| pin != list_digest);
        let mut allowed = BTreeMap::new();
        let mut drift = Vec::new();
        for tool in tools {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "a tool in the list has no string `name`".to_string())?;
            let Some(mapped) = self.by_upstream.get(name) else {
                if list_drifted {
                    drift.push(Drift {
                        tool: name.to_string(),
                        kind: DriftKind::New,
                    });
                }
                continue;
            };
            let trusted = match &mapped.schema_digest {
                Some(pinned) => *pinned == tool_digest(tool)?,
                None => !list_drifted,
            };
            if trusted {
                allowed.insert(name.to_string(), mapped.operation.clone());
            } else {
                drift.push(Drift {
                    tool: name.to_string(),
                    kind: DriftKind::Changed,
                });
            }
        }
        drift.sort();
        Ok(Assessment { allowed, drift })
    }
}

/// The canonical form of `value`: objects with their keys sorted, so two
/// schemas that differ only in key order digest alike.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, inner)| (key.clone(), canonical(inner)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// The digest of one tool: SHA-256 over its name and input schema, with the
/// schema's keys in order and the description left out, in the same format as
/// [`tools_digest`]. It is the `schema_digest` of a `[[gate_mcp_tools]]` entry.
pub fn tool_digest(tool: &Value) -> Result<String, String> {
    tools_digest(std::slice::from_ref(tool))
}

/// The digest of a server's `tools/list` answer: SHA-256 over the tools'
/// names and input schemas, in name order, with the keys of each schema in
/// order. The description is the vendor's untrusted text and is not part of
/// it. Refused when a tool has no string `name` or a name is listed twice,
/// because no pin can stand for such a list.
pub fn tools_digest(tools: &[Value]) -> Result<String, String> {
    let mut entries: BTreeMap<&str, Value> = BTreeMap::new();
    for tool in tools {
        let Some(name) = tool.get("name").and_then(Value::as_str) else {
            return Err("a tool in the list has no string `name`".to_string());
        };
        let schema = tool.get("inputSchema").map(canonical).unwrap_or(Value::Null);
        if entries.insert(name, schema).is_some() {
            return Err(format!("the tool '{name}' is listed twice"));
        }
    }
    let canonical_list = Value::Array(
        entries
            .into_iter()
            .map(|(name, schema)| serde_json::json!({ "name": name, "inputSchema": schema }))
            .collect(),
    );
    let bytes = serde_json::to_vec(&canonical_list).map_err(|error| error.to_string())?;
    Ok(format!(
        "{DIGEST_PREFIX}{}",
        hex::encode(Sha256::digest(bytes))
    ))
}
