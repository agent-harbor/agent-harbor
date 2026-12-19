// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The files and directories a `/prepare-session` body names
//! (specs/Remote-LLM-Proxy.md, RLP-AREQ10, "Session paths" and "Credential
//! sources"; SEC-897).
//!
//! Every path field of the body must lie beneath one of the proxy's session
//! path roots ([`SessionPathRoots`]): absolute, with no `.` or `..`
//! component, and with no existing component between the root and the path
//! a symbolic link. The check runs over the whole body before any field is
//! used ([`middleware`]), so a refused request reads, creates and opens
//! nothing. With client authentication, a provider's dynamic credential
//! source (credential files on this host) is refused outright: such a proxy
//! serves remote clients.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// The route whose body this module checks.
pub const PREPARE_SESSION_PATH: &str = "/prepare-session";

/// The largest `/prepare-session` body read.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Why a path was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathRefusal {
    /// Not an absolute path.
    NotAbsolute,
    /// A `.` or `..` component.
    DotComponent,
    /// Beneath none of the roots.
    OutsideRoots,
    /// An existing component below the root is a symbolic link.
    SymbolicLink,
    /// A component below the root could not be examined.
    Unreadable,
    /// The field is not a string.
    NotAString,
}

impl PathRefusal {
    /// A short description, for the refusal.
    pub fn describe(self) -> &'static str {
        match self {
            Self::NotAbsolute => "is not an absolute path",
            Self::DotComponent => "has a . or .. component",
            Self::OutsideRoots => "is outside the proxy's session path roots",
            Self::SymbolicLink => "passes through a symbolic link",
            Self::Unreadable => "could not be examined",
            Self::NotAString => "is not a path string",
        }
    }
}

/// The directories session paths must lie beneath. Each root is kept as
/// given and, when it exists, as its canonical form, so a path naming
/// either form is recognised.
#[derive(Debug, Clone, Default)]
pub struct SessionPathRoots {
    roots: Vec<PathBuf>,
}

impl SessionPathRoots {
    /// The roots `dirs` names.
    pub fn new(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut roots = Vec::new();
        for dir in dirs {
            if !dir.is_absolute() {
                continue;
            }
            match std::fs::canonicalize(&dir) {
                Ok(canonical) if canonical != dir => roots.push(canonical),
                _ => {}
            }
            roots.push(dir);
        }
        Self { roots }
    }

    /// The Agent Harbor directories of the proxy's own user: `$AH_HOME`,
    /// `~/.agent-harbor`, the configuration directory's and the local data
    /// directory's `agent-harbor`, the request capture root, and the socket
    /// directory (`$AH_SOCKET_DIR`, `$XDG_RUNTIME_DIR/ah`).
    pub fn for_current_user() -> Self {
        let env_dir = |name: &str| {
            std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
        };
        let mut dirs = Vec::new();
        dirs.extend(env_dir("AH_HOME"));
        dirs.extend(ah_core::user_home::ah_base_config_dir());
        dirs.extend(
            ah_core::user_home::resolve_effective_user_home()
                .map(|home| home.join(".agent-harbor")),
        );
        dirs.extend(
            ah_core::user_home::resolve_effective_local_data_dir()
                .map(|dir| dir.join("agent-harbor")),
        );
        dirs.push(ah_domain_types::capture_dir::default_capture_root());
        dirs.extend(env_dir("AH_SOCKET_DIR"));
        dirs.extend(env_dir("XDG_RUNTIME_DIR").map(|dir| dir.join("ah")));
        Self::new(dirs)
    }

    /// The roots, for the start log.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Whether `path` may be used (module docs).
    pub fn check(&self, path: &Path) -> Result<(), PathRefusal> {
        if !path.is_absolute() {
            return Err(PathRefusal::NotAbsolute);
        }
        if path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
        {
            return Err(PathRefusal::DotComponent);
        }
        let Some((root, below)) = self
            .roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok().map(|below| (root, below)))
        else {
            return Err(PathRefusal::OutsideRoots);
        };
        // Every existing component below the root, examined without
        // following it; the first missing one ends the walk (the rest does
        // not exist yet, and is created beneath a checked directory).
        let mut current = root.clone();
        for component in below.components() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(PathRefusal::SymbolicLink);
                }
                Ok(_) => {}
                // Missing, or beneath a regular file: nothing exists further
                // down, so no link can be there either.
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    break;
                }
                Err(_) => return Err(PathRefusal::Unreadable),
            }
        }
        Ok(())
    }
}

/// The path fields of a `/prepare-session` body, as (JSON pointer, value).
pub fn path_fields(body: &Value) -> Vec<(String, &Value)> {
    let mut fields = Vec::new();
    let mut add = |pointer: String| {
        if let Some(value) = body.pointer(&pointer).filter(|value| !value.is_null()) {
            fields.push((pointer, value));
        }
    };
    let providers = body.get("providers").and_then(Value::as_array).map_or(0, Vec::len);
    for index in 0..providers {
        add(format!(
            "/providers/{index}/dynamic_credential_source/credentials_storage_path"
        ));
        add(format!(
            "/providers/{index}/dynamic_credential_source/primary_credential_path"
        ));
        add(format!(
            "/providers/{index}/browser_backend/browser_profile_path"
        ));
    }
    for pointer in [
        "/session_account_binding/database",
        "/monitor_bootstrap/ledger",
        "/monitor_bootstrap/database",
        "/proxy_note/ledger",
        "/proxy_note/database",
        "/proxy_note/endpoint",
    ] {
        add(pointer.to_string());
    }
    fields
}

/// Whether some provider of `body` names a dynamic credential source.
pub fn names_a_credential_source(body: &Value) -> bool {
    body.get("providers").and_then(Value::as_array).is_some_and(|providers| {
        providers.iter().any(|provider| {
            provider
                .get("dynamic_credential_source")
                .is_some_and(|source| !source.is_null())
        })
    })
}

/// Check every path field of `body` against `roots`; the first refused
/// field and why.
pub fn check_body(body: &Value, roots: &SessionPathRoots) -> Result<(), (String, PathRefusal)> {
    for (pointer, value) in path_fields(body) {
        let Some(path) = value.as_str() else {
            return Err((pointer, PathRefusal::NotAString));
        };
        roots.check(Path::new(path)).map_err(|refusal| (pointer, refusal))?;
    }
    Ok(())
}

/// The policy [`middleware`] applies.
#[derive(Debug, Clone)]
pub struct SessionPathPolicy {
    /// The session path roots.
    pub roots: SessionPathRoots,
    /// Whether the proxy authenticates its clients (and so may serve remote
    /// ones): a dynamic credential source is then refused.
    pub client_authentication: bool,
}

fn refusal(code: &str, message: String) -> Response {
    (
        StatusCode::BAD_REQUEST,
        axum::Json(serde_json::json!({ "error": { "type": code, "message": message } })),
    )
        .into_response()
}

/// Check a `/prepare-session` body before the route sees it (module docs).
/// The refusal names the field, never its value.
pub async fn middleware(
    State(policy): State<Arc<SessionPathPolicy>>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != PREPARE_SESSION_PATH {
        return next.run(request).await;
    }
    let (mut parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else {
        return refusal(
            "body_too_large",
            "the request body is too large".to_string(),
        );
    };
    if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
        if policy.client_authentication && names_a_credential_source(&value) {
            tracing::warn!(
                event = "llm_proxy_request_refused",
                reason = "credential_source_not_local",
                "refused a dynamic credential source on a proxy with client authentication"
            );
            return refusal(
                "credential_source_not_local",
                "a proxy with client authentication reads no credential files on its host; \
                 send the credentials in the provider's headers"
                    .to_string(),
            );
        }
        if let Err((pointer, why)) = check_body(&value, &policy.roots) {
            tracing::warn!(
                event = "llm_proxy_request_refused",
                reason = "session_path_outside_roots",
                field = %pointer,
                why = why.describe(),
                "refused a session path"
            );
            return refusal(
                "session_path_outside_roots",
                format!("{pointer} {}", why.describe()),
            );
        }
    }
    // A body that is not JSON is the route's to refuse, as before.
    parts.headers.remove(header::CONTENT_LENGTH);
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> (tempfile::TempDir, SessionPathRoots) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("capture")).unwrap();
        let roots = SessionPathRoots::new([root]);
        (dir, roots)
    }

    #[test]
    fn a_path_must_be_absolute_plain_and_beneath_a_root() {
        let (dir, roots) = tree();
        let root = dir.path().join("root");
        assert_eq!(
            roots.check(&root.join("capture/synthesized-turns.jsonl")),
            Ok(())
        );
        assert_eq!(roots.check(&root.join("not/yet/created.sqlite")), Ok(()));
        assert_eq!(
            roots.check(Path::new("/opt/elsewhere/notes.txt")),
            Err(PathRefusal::OutsideRoots)
        );
        assert_eq!(
            roots.check(Path::new("relative/daemon.sqlite")),
            Err(PathRefusal::NotAbsolute)
        );
        assert_eq!(
            roots.check(&root.join("capture/../../../opt/elsewhere/notes.txt")),
            Err(PathRefusal::DotComponent)
        );
        assert_eq!(
            roots.check(&dir.path().join("sibling")),
            Err(PathRefusal::OutsideRoots)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_below_the_root_is_refused() {
        let (dir, roots) = tree();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert_eq!(
            roots.check(&root.join("link/secret")),
            Err(PathRefusal::SymbolicLink)
        );
        std::os::unix::fs::symlink(outside.join("secret"), root.join("capture/file")).unwrap();
        assert_eq!(
            roots.check(&root.join("capture/file")),
            Err(PathRefusal::SymbolicLink)
        );
    }

    #[test]
    fn a_path_beneath_a_regular_file_is_not_refused_as_unreadable() {
        let (dir, roots) = tree();
        let root = dir.path().join("root");
        std::fs::write(root.join("plain-file"), "x").unwrap();
        // Nothing can exist beneath a file; the consumer's own open fails.
        assert_eq!(roots.check(&root.join("plain-file/daemon.sqlite")), Ok(()));
    }

    #[test]
    fn every_path_field_of_the_body_is_checked() {
        let (dir, roots) = tree();
        let inside = dir.path().join("root/capture/x").display().to_string();
        let fields = [
            "/providers/0/dynamic_credential_source/credentials_storage_path",
            "/providers/0/dynamic_credential_source/primary_credential_path",
            "/providers/0/browser_backend/browser_profile_path",
            "/session_account_binding/database",
            "/monitor_bootstrap/ledger",
            "/monitor_bootstrap/database",
            "/proxy_note/ledger",
            "/proxy_note/database",
            "/proxy_note/endpoint",
        ];
        let body = |outside_at: Option<&str>| {
            let path = |pointer: &str| {
                if Some(pointer) == outside_at {
                    "/opt/elsewhere/notes.txt".to_string()
                } else {
                    inside.clone()
                }
            };
            json!({
                "providers": [{
                    "dynamic_credential_source": {
                        "credentials_storage_path": path(fields[0]),
                        "primary_credential_path": path(fields[1]),
                    },
                    "browser_backend": { "browser_profile_path": path(fields[2]) },
                }],
                "session_account_binding": { "database": path(fields[3]) },
                "monitor_bootstrap": { "ledger": path(fields[4]), "database": path(fields[5]) },
                "proxy_note": {
                    "ledger": path(fields[6]),
                    "database": path(fields[7]),
                    "endpoint": path(fields[8]),
                },
            })
        };
        assert_eq!(check_body(&body(None), &roots), Ok(()));
        assert_eq!(path_fields(&body(None)).len(), fields.len());
        for field in fields {
            assert_eq!(
                check_body(&body(Some(field)), &roots),
                Err((field.to_string(), PathRefusal::OutsideRoots)),
                "{field}"
            );
        }
        let not_a_string = json!({ "session_account_binding": { "database": 7 } });
        assert_eq!(
            check_body(&not_a_string, &roots),
            Err((
                "/session_account_binding/database".to_string(),
                PathRefusal::NotAString
            ))
        );
        assert!(names_a_credential_source(&body(None)));
        assert!(!names_a_credential_source(
            &json!({ "providers": [{ "name": "anthropic" }] })
        ));
    }
}
