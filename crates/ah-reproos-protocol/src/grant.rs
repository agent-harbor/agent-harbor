// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grants, their scope grammars, canonical workspace paths, and the grants
//! each operation exercises (spec §"Capabilities", §"Path safety").
//!
//! A provider uses `required_grants` to fill a plan's
//! `declaredCapabilities` exactly as the host will check them.

use crate::error::{Refusal, RefusalReason};
use crate::model::Operation;
use crate::vocab::{CapabilityKind, OperationKind};

/// Spec bounds.
pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_PATH_COMPONENT_BYTES: usize = 255;
pub const MAX_SCOPE_BYTES: usize = 4096;

/// The target of `ownership.resolve` that names the focused application.
pub const ACTIVE_APP_TARGET: &str = "active-app";

/// One `(kind, scope)` capability. `scope` is empty for scopeless kinds.
/// Orders by kind declaration order, then bytewise by scope. A plan encodes
/// its grants in another order, that of their text (`model`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Grant {
    pub kind: CapabilityKind,
    pub scope: String,
}

enum ScopeGrammar {
    None,
    Package,
    AbsPath,
    Identifier,
    Generation,
    Publish,
}

fn grammar_of(kind: CapabilityKind) -> ScopeGrammar {
    use CapabilityKind::*;
    match kind {
        ContextActiveApp | ContextSelection => ScopeGrammar::None,
        ContextPackage | WorkspaceCreate | SourceRead | SourceWrite | BuildRun | TestRun
        | DebugAttach | PreviewRun | DesktopAutomate => ScopeGrammar::Package,
        ContextFile => ScopeGrammar::AbsPath,
        ContextScreenshot | NetworkEgress | CredentialsUse => ScopeGrammar::Identifier,
        SystemGeneration => ScopeGrammar::Generation,
        RemixPublish => ScopeGrammar::Publish,
    }
}

/// Package names as the catalogs spell them: an ASCII letter or digit, then
/// letters, digits, `.`, `_`, `+` or `-`; at most 128 bytes.
pub fn is_package_name(s: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s[0].is_ascii_alphanumeric()
        && s.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-'))
}

/// Host-assigned identifiers: 1..128 bytes of `[A-Za-z0-9._:-]`.
pub fn is_identifier(s: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

/// A canonical workspace-relative path: UTF-8, `/`-separated, non-empty, no
/// `.`/`..`/empty component, no leading `/`, no NUL or backslash, at most
/// 4096 bytes and 255 per component. Non-canonical paths are refused, never
/// repaired.
pub fn is_canonical_rel_path(p: &[u8]) -> bool {
    if p.is_empty() || p.len() > MAX_PATH_BYTES || p[0] == b'/' {
        return false;
    }
    if p.contains(&0) || p.contains(&b'\\') || std::str::from_utf8(p).is_err() {
        return false;
    }
    p.split(|c| *c == b'/').all(|comp| {
        !comp.is_empty() && comp != b"." && comp != b".." && comp.len() <= MAX_PATH_COMPONENT_BYTES
    })
}

/// A canonical absolute path: `/` followed by a canonical relative path.
pub fn is_canonical_abs_path(p: &[u8]) -> bool {
    p.len() > 1 && p[0] == b'/' && is_canonical_rel_path(&p[1..])
}

impl Grant {
    pub fn new(kind: CapabilityKind, scope: impl Into<String>) -> Self {
        Self {
            kind,
            scope: scope.into(),
        }
    }

    /// Refuse a grant whose scope does not parse under its kind's grammar.
    pub fn validate(&self) -> Result<(), Refusal> {
        if self.scope.len() > MAX_SCOPE_BYTES {
            return Err(Refusal::new(
                RefusalReason::BoundsExceeded,
                format!("scope of {}", self.kind),
            ));
        }
        let s = self.scope.as_bytes();
        let ok = match grammar_of(self.kind) {
            ScopeGrammar::None => s.is_empty(),
            ScopeGrammar::Package => is_package_name(s),
            ScopeGrammar::AbsPath => is_canonical_abs_path(s),
            ScopeGrammar::Identifier => is_identifier(s),
            ScopeGrammar::Generation => matches!(s, b"stage" | b"activate" | b"rollback"),
            ScopeGrammar::Publish => matches!(s, b"private" | b"export" | b"marketplace"),
        };
        if ok {
            Ok(())
        } else {
            Err(Refusal::new(
                RefusalReason::BadScope,
                format!("{} does not take scope {:?}", self.kind, self.scope),
            ))
        }
    }

    /// Parse `kind` or `kind:scope`. Validated, and only the canonical
    /// spelling is accepted: `kind:` with an empty scope is refused rather
    /// than read as the scopeless grant.
    pub fn parse(s: &str) -> Result<Self, Refusal> {
        let (k, scope) = match s.find(':') {
            Some(i) => (&s[..i], &s[i + 1..]),
            None => (s, ""),
        };
        let g = Grant::new(
            CapabilityKind::parse_or(k, RefusalReason::UnknownCapability)?,
            scope,
        );
        g.validate()?;
        if g.to_string() != s {
            return Err(Refusal::new(
                RefusalReason::BadScope,
                format!("non-canonical grant spelling {s:?}"),
            ));
        }
        Ok(g)
    }

    /// Grants a session can never hold: they are conferred per plan by an
    /// approval. `remix.publish:private` is the one publication a session
    /// may hold.
    pub fn is_approval_only(&self) -> bool {
        match self.kind {
            CapabilityKind::NetworkEgress
            | CapabilityKind::CredentialsUse
            | CapabilityKind::SystemGeneration => true,
            CapabilityKind::RemixPublish => self.scope != "private",
            _ => false,
        }
    }
}

impl std::fmt::Display for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.scope.is_empty() {
            f.write_str(self.kind.as_str())
        } else {
            write!(f, "{}:{}", self.kind, self.scope)
        }
    }
}

/// Sorted, duplicate-free copy of `grants`, to compare two sets.
pub fn sorted_unique(grants: &[Grant]) -> Vec<Grant> {
    let mut v = grants.to_vec();
    v.sort();
    v.dedup();
    v
}

/// Operations whose target is a session workspace id.
pub fn uses_workspace_target(kind: OperationKind) -> bool {
    use OperationKind::*;
    matches!(
        kind,
        SourceRead
            | SourceWrite
            | SourceList
            | SourceDiff
            | BuildRun
            | TestRun
            | PreviewStart
            | PreviewStop
            | GenerationStage
            | RemixCapture
            | RemixExport
            | RemixSubmit
    )
}

fn arg_scope(op: &Operation, name: &str) -> Result<String, Refusal> {
    // Argument values are bytes; a scope must be text. Bytes that are not
    // UTF-8 cannot satisfy any scope grammar, so they refuse as a bad scope.
    String::from_utf8(op.arg(name).to_vec()).map_err(|_| {
        Refusal::new(
            RefusalReason::BadScope,
            format!("argument {name} is not UTF-8"),
        )
    })
}

/// Every grant `op` exercises, in the order the reference implementation
/// lists them. `package_of_target` is the package of the workspace `op`
/// targets (ignored for operations that do not target a workspace).
pub fn required_grants(op: &Operation, package_of_target: &str) -> Result<Vec<Grant>, Refusal> {
    use CapabilityKind as C;
    use OperationKind as O;
    let pkg = package_of_target;
    let mut out = Vec::new();
    match op.kind {
        O::OwnershipResolve => {
            if op.target == ACTIVE_APP_TARGET {
                out.push(Grant::new(C::ContextActiveApp, ""));
            } else {
                out.push(Grant::new(C::ContextPackage, op.target.clone()));
            }
        }
        O::CheckoutCreate | O::CheckoutReapply => {
            out.push(Grant::new(C::WorkspaceCreate, op.target.clone()))
        }
        O::SourceRead | O::SourceList | O::SourceDiff => out.push(Grant::new(C::SourceRead, pkg)),
        O::SourceWrite => out.push(Grant::new(C::SourceWrite, pkg)),
        O::BuildRun | O::TestRun => {
            let kind = if op.kind == O::BuildRun {
                C::BuildRun
            } else {
                C::TestRun
            };
            out.push(Grant::new(kind, pkg));
            if op.has_arg("network") {
                out.push(Grant::new(C::NetworkEgress, arg_scope(op, "network")?));
            }
        }
        O::PreviewStart | O::PreviewStop => {
            out.push(Grant::new(C::PreviewRun, pkg));
            if op.arg("automate") == b"1" {
                out.push(Grant::new(C::DesktopAutomate, pkg));
            }
            if op.arg("debug") == b"1" {
                out.push(Grant::new(C::DebugAttach, pkg));
            }
        }
        O::GenerationStage => out.push(Grant::new(C::SystemGeneration, "stage")),
        O::GenerationActivate => out.push(Grant::new(C::SystemGeneration, "activate")),
        O::GenerationRollback => out.push(Grant::new(C::SystemGeneration, "rollback")),
        O::RemixCapture => out.push(Grant::new(C::RemixPublish, "private")),
        O::RemixExport => out.push(Grant::new(C::RemixPublish, "export")),
        O::RemixSubmit => {
            out.push(Grant::new(C::RemixPublish, "marketplace"));
            out.push(Grant::new(C::CredentialsUse, arg_scope(op, "credential")?));
        }
        // Composing local Remixes produces a workspace for the target
        // package (a package name, not a workspace id); its `releases`
        // argument names the composed releases.
        O::RemixCompose => out.push(Grant::new(C::WorkspaceCreate, op.target.clone())),
    }
    for g in &out {
        g.validate()?;
    }
    Ok(out)
}
