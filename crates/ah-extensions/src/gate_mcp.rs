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

/// The map from a wrapped server's upstream tool names to operations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolMap {
    by_upstream: HashMap<String, String>,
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
                .map(|tool| (tool.upstream.clone(), tool.operation.clone()))
                .collect(),
        }
    }

    /// The operation the vendor's tool `upstream` is, matched exactly, or
    /// `None` when no entry maps it (the gateway then hides and refuses it).
    pub fn operation(&self, upstream: &str) -> Option<&str> {
        self.by_upstream.get(upstream).map(String::as_str)
    }

    /// How many upstream tools the map names.
    pub fn len(&self) -> usize {
        self.by_upstream.len()
    }

    /// Whether the map names no tool.
    pub fn is_empty(&self) -> bool {
        self.by_upstream.is_empty()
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
