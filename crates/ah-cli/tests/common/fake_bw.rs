// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A fake Bitwarden CLI (`bw`) for the passkey importer's tests
//! (`specs/Passkey-Credential-Importer.md` § Source, decisions 1 and 6).
//!
//! # Why a fake
//!
//! No Bitwarden server or vault is available in CI, and a test must never
//! touch the operator's real vault. The fake is a shell script placed first on
//! the `PATH` of the `ah` under test. It records every call's argv and whether
//! `BW_SESSION` was present, and serves fixed JSON shaped like the real CLI's
//! `bw status` and `bw get item <id>` answers. The live check against a real
//! Bitwarden item is DEFERRED-NEEDS-LIVE (PCI-M3) and never claimed here.
//!
//! A `bw export` is a violation of decision 6 whatever its arguments: the fake
//! refuses it and records it, so a test can fail on it.
//!
//! The fake's own directory is baked into the script rather than passed in an
//! environment variable, so the fake works whatever environment the adapter
//! gives its child.

#![allow(dead_code)] // Each test binary uses part of the fake.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

/// One fake `bw` and its records.
pub struct FakeBw {
    /// The directory holding the script (`bin/bw`), its fixtures and records.
    dir: PathBuf,
}

/// One recorded call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BwCall {
    /// argv after the program name.
    pub args: Vec<String>,
    /// Whether `BW_SESSION` was set in the call's environment.
    pub had_session_env: bool,
}

impl FakeBw {
    /// A fake under `dir` (created), whose `bw status` answers `status`
    /// (`unauthenticated`, `locked` or `unlocked`).
    pub fn new(dir: &Path, status: &str) -> Self {
        let fake = Self {
            dir: dir.to_path_buf(),
        };
        std::fs::create_dir_all(fake.dir.join("bin")).expect("fake bw bin dir");
        std::fs::create_dir_all(fake.dir.join("items")).expect("fake bw items dir");
        fake.set_status(status);
        let script = format!(
            r#"#!/usr/bin/env bash
# Fake Bitwarden CLI for Agent Harbor passkey importer tests.
set -u
dir={dir}
{{
  printf 'CALL'
  for a in "$@"; do printf '\t%s' "$a"; done
  if [ -n "${{BW_SESSION+set}}" ]; then printf '\tSESSION_ENV=set'; else printf '\tSESSION_ENV=unset'; fi
  printf '\n'
}} >> "$dir/calls.log"
case "${{1-}}" in
  export)
    echo "export" >> "$dir/violations.log"
    echo "fake bw: 'bw export' is forbidden by decision 6" >&2
    exit 97
    ;;
  status)
    cat "$dir/status.json"
    ;;
  unlock)
    if [ -f "$dir/session.key" ]; then cat "$dir/session.key"; else exit 1; fi
    ;;
  get)
    if [ "${{2-}}" = item ] && [ -f "$dir/items/${{3-}}.json" ]; then
      cat "$dir/items/${{3}}.json"
    else
      echo "Not found." >&2
      exit 1
    fi
    ;;
  *)
    echo "fake bw: unsupported command ${{1-}}" >&2
    exit 2
    ;;
esac
"#,
            dir = shell_quote(&fake.dir.display().to_string()),
        );
        let path = fake.dir.join("bin").join("bw");
        std::fs::write(&path, script).expect("write fake bw");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake bw");
        fake
    }

    /// The directory to put first on `PATH`.
    pub fn bin_dir(&self) -> PathBuf {
        self.dir.join("bin")
    }

    /// `PATH` with the fake first, then `rest`.
    pub fn path_with(&self, rest: &str) -> String {
        format!("{}:{rest}", self.bin_dir().display())
    }

    /// Change what `bw status` answers.
    pub fn set_status(&self, status: &str) {
        let body = serde_json::json!({
            "serverUrl": null,
            "lastSync": "2026-11-21T00:00:00.000Z",
            "userEmail": "operator@example.invalid",
            "userId": "00000000-0000-0000-0000-000000000000",
            "status": status,
        });
        std::fs::write(self.dir.join("status.json"), body.to_string())
            .expect("write fake bw status");
    }

    /// Serve `item` (a `bw get item` JSON object) under `id`.
    pub fn put_item(&self, id: &str, item: &serde_json::Value) {
        std::fs::write(
            self.dir.join("items").join(format!("{id}.json")),
            item.to_string(),
        )
        .expect("write fake bw item");
    }

    /// Make `bw unlock --raw` print `session_key`.
    pub fn set_unlock_session(&self, session_key: &str) {
        std::fs::write(self.dir.join("session.key"), session_key).expect("write fake bw session");
    }

    /// Every call recorded so far, in order.
    pub fn calls(&self) -> Vec<BwCall> {
        let Ok(text) = std::fs::read_to_string(self.dir.join("calls.log")) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|line| {
                let mut fields: Vec<&str> = line.split('\t').collect();
                if fields.first() != Some(&"CALL") {
                    return None;
                }
                let session = fields.pop()?;
                Some(BwCall {
                    args: fields[1..].iter().map(|s| (*s).to_owned()).collect(),
                    had_session_env: session == "SESSION_ENV=set",
                })
            })
            .collect()
    }

    /// Whether any call was a `bw export`.
    pub fn export_attempted(&self) -> bool {
        self.dir.join("violations.log").exists()
            || self
                .calls()
                .iter()
                .any(|call| call.args.first().map(String::as_str) == Some("export"))
    }
}

/// `value` as one single-quoted shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}
