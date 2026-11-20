// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the backend keeps of Reprobuild's key documents.
//!
//! A `reprobuild.action-key.v1` document (`repro cache key --json`) says
//! what an action's portable key is made of. Two parts of it are not the
//! key: the absolute path of the project it was planned in (`project`, also
//! inside the evidence of the producers it depends on) and the portable
//! record this host holds for it (`recorded`), which names this host's
//! paths. [`normalize`] removes both, so that a document is the same bytes
//! wherever the project was planned and whatever the host remembers. The
//! normalized document is what an entry stores (so `compatible` can ask
//! `repro cache explain` why two entries differ after a bundle has moved
//! them to another host), and [`signature`] is what the entry's identity
//! takes from it.
//!
//! Nothing here computes a key: the weak key, the declared inputs and their
//! identities are `repro`'s, and a change in any of them (a flag, a define,
//! the toolchain, a source's content) is a change in the signature.

use ah_cache_algebra::digest::canonical_hex;
use serde_json::{Map, Value};
use std::path::Path;

/// The placeholder `repro` itself uses for the project root in the paths of
/// its documents.
pub const PROJECT_PLACEHOLDER: &str = "${project}";

/// `document` without the parts that name a place: every occurrence of
/// `project`'s path becomes [`PROJECT_PLACEHOLDER`], and every `recorded`
/// and `recordedNote` member (this host's record of the key) is dropped.
pub fn normalize(document: &Value, project: &Path) -> Value {
    let project = project.display().to_string();
    scrub(document, &project)
}

fn scrub(value: &Value, project: &str) -> Value {
    match value {
        Value::String(text) => Value::String(if project.is_empty() {
            text.clone()
        } else {
            text.replace(project, PROJECT_PLACEHOLDER)
        }),
        Value::Array(items) => Value::Array(items.iter().map(|v| scrub(v, project)).collect()),
        Value::Object(members) => {
            let mut scrubbed = Map::new();
            for (name, member) in members {
                if name == "recorded" || name == "recordedNote" {
                    continue;
                }
                scrubbed.insert(name.clone(), scrub(member, project));
            }
            Value::Object(scrubbed)
        }
        other => other.clone(),
    }
}

/// What an action contributes to an entry's identity: its weak key and the
/// digest of its declared inputs' identities and its producers' evidence
/// (so a source file's content, or a generated input that names a checkout,
/// is in it). `document` must be [`normalize`]d.
pub fn signature(document: &Value) -> Result<Value, String> {
    let weak = document
        .get("weak")
        .and_then(Value::as_str)
        .filter(|weak| !weak.is_empty())
        .ok_or("a key document has no weak key")?;
    let inputs = document.get("inputs").cloned().unwrap_or(Value::Null);
    Ok(serde_json::json!({
        "weak": weak,
        "inputs": canonical_hex(&inputs)?,
    }))
}

/// The file name an action's key document is stored under: its id with
/// every character outside `[A-Za-z0-9._-]` as `%XX`, so any id is a safe
/// file name.
pub fn file_name(action_id: &str) -> String {
    let mut name = String::new();
    for byte in action_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("{name}.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(project: &str, weak: &str) -> Value {
        json!({
            "schema": "reprobuild.action-key.v1",
            "actionId": "compile",
            "project": project,
            "weak": weak,
            "inputs": [
                {"path": "${project}/src/a.c", "identity": "file:aa"},
                {"path": "${project}/out/a.o", "identity": "",
                 "producer": {"actionId": "gen", "project": project, "weak": "w"}}
            ],
            "recorded": {"strong": "s", "inputs": [{"path": project}]},
            "recordedNote": project
        })
    }

    #[test]
    fn two_plannings_in_two_places_normalize_to_one_document() {
        let one = normalize(&document("/a/one/repo", "w1"), Path::new("/a/one/repo"));
        let two = normalize(
            &document("/b/deeper/two/repo", "w1"),
            Path::new("/b/deeper/two/repo"),
        );
        assert_eq!(one, two);
        assert_eq!(one["project"], PROJECT_PLACEHOLDER);
        assert_eq!(one["inputs"][1]["producer"]["project"], PROJECT_PLACEHOLDER);
        assert!(one.get("recorded").is_none() && one.get("recordedNote").is_none());
    }

    #[test]
    fn the_signature_follows_the_weak_key_and_the_inputs_only() {
        let base = normalize(&document("/a/repo", "w1"), Path::new("/a/repo"));
        let same = normalize(&document("/z/repo", "w1"), Path::new("/z/repo"));
        assert_eq!(signature(&base).unwrap(), signature(&same).unwrap());
        let other_key = normalize(&document("/a/repo", "w2"), Path::new("/a/repo"));
        assert_ne!(signature(&base).unwrap(), signature(&other_key).unwrap());
        let mut other_input = base.clone();
        other_input["inputs"][0]["identity"] = json!("file:bb");
        assert_ne!(signature(&base).unwrap(), signature(&other_input).unwrap());
    }

    #[test]
    fn a_document_without_a_weak_key_has_no_signature() {
        assert!(signature(&json!({"inputs": []})).is_err());
        assert!(signature(&json!({"weak": "", "inputs": []})).is_err());
    }

    #[test]
    fn an_action_id_is_a_safe_file_name() {
        assert_eq!(file_name("alpha-compile"), "alpha-compile.json");
        assert_eq!(file_name("../x/y z"), "..%2Fx%2Fy%20z.json");
    }
}
