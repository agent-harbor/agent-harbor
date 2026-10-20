// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in for the `grok` CLI's `grok login`, shared by the
//! `ah credentials add` suites through `#[path]`.
//!
//! Why a fake: the real `grok login` is an interactive browser OAuth flow
//! against xAI, which a test cannot complete and must not run with a real
//! account. `ah credentials add grok` runs the agent's login in an isolated
//! HOME and then reads `<HOME>/.grok/auth.json` (`GrokAgent::launch_for_login`
//! and `extract_credentials`). This script, selected with `AH_GROK_BINARY`,
//! does only what that contract needs: on `login` it writes an `auth.json` in
//! the shape `grok login` writes, with a refresh token one level down, into
//! the `GROK_HOME` that `ah` gives it, and exits 0. Everything after the login
//! (classification, registry, sealing, push) is the real `ah` binary.
//!
//! Every token it writes is an obviously fake fixture string.

/// The env var `GrokAgent::new` reads to locate the `grok` binary.
pub const GROK_BINARY_ENV: &str = "AH_GROK_BINARY";

/// Write the fake `grok` script into `dir` and return its path. Unix only:
/// include this module with `#[cfg(unix)]`.
pub fn write_fake_grok_login(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir).expect("create fake grok dir");
    let path = dir.join("grok");
    let script = r#"#!/bin/sh
# Fake `grok login` for tests: see tests/common/fake_grok_login.rs.
[ "$1" = "login" ] || { echo "fake grok supports only 'login'" >&2; exit 2; }
[ -n "$GROK_HOME" ] || { echo "GROK_HOME is not set" >&2; exit 3; }
mkdir -p "$GROK_HOME" || exit 4
cat > "$GROK_HOME/auth.json" <<'JSON'
{
  "https://auth.x.ai::fixture-client": {
    "key": "fixture-grok-access",
    "auth_mode": "oidc",
    "refresh_token": "fixture-grok-refresh",
    "expires_at": "2099-01-01T00:00:00.000Z"
  }
}
JSON
"#;
    std::fs::write(&path, script).expect("write fake grok");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake grok");
    path
}
