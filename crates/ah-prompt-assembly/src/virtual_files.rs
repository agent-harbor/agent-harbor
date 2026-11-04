// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Admin `ah-db://` virtual files named by prompt fragments.
//!
//! `specs/Extensions.md` § "`[[prompt_fragments]]`" lets a fragment's `path`
//! name an admin-managed virtual file (`ah-db://$org/<name>`,
//! `ah-db://$team/<name>`; `specs/Configuration.md` § "File references and
//! virtual files"). Its content lives in the server's database
//! (`config_files`), at the scope of the organization, team, workspace or
//! repository the session runs under, so only a launch path holding that
//! database and that scope can read it: the REST server's spawn paths, and a
//! local CLI launch with no server configured, which reads the local
//! deployment's database (tenant zero) that this machine's server shares. They
//! read every such file before assembling ([`resolve_virtual_fragments`]) and
//! hand the contents to [`crate::assemble`], which is synchronous and touches
//! no database. A launch path that cannot read them (a local launch configured
//! to use a remote server) passes none, and a fragment that names one refuses
//! the launch rather than dropping its text.

use std::collections::BTreeMap;

/// The session scope virtual files are read at, re-exported so a launch path
/// names it without depending on the resolver crate itself.
pub use ah_file_ref::ScopeContext;
use ah_file_ref::{FileRef, FileRefResolver};
use ah_lib_loader::AhLib;
use ah_local_db::Database;
use anyhow::Context as _;

use crate::extensions::AssemblyExtension;

/// Whether a fragment `path` names an `ah-db://` virtual file. Parsed rather
/// than prefix-matched, so the decision is the one the resolver makes.
#[must_use]
pub fn is_virtual_file(path: &str) -> bool {
    matches!(FileRef::parse(path), Ok(FileRef::Db { .. }))
}

/// The distinct `ah-db://` references the fragments of `extensions` name, in
/// a stable order.
#[must_use]
pub fn virtual_fragment_references<'a>(
    extensions: impl IntoIterator<Item = &'a AssemblyExtension>,
) -> Vec<String> {
    let mut references: Vec<String> = extensions
        .into_iter()
        .flat_map(|extension| extension.manifest.prompt_fragments.iter())
        .filter_map(|fragment| fragment.path.as_deref())
        .filter(|path| is_virtual_file(path))
        .map(str::to_string)
        .collect();
    references.sort();
    references.dedup();
    references
}

/// Read every `ah-db://` virtual file the fragments of `extensions` name,
/// through the shared file-reference resolver at the session's `scope`, each
/// in the scope organization's signed tenant transaction on `db` (hosted
/// PostgreSQL holds `config_files` under forced row-level security).
///
/// A file that does not exist is left out of the answer rather than failing
/// here, so the error names the fragment that needed it: assembly refuses a
/// fragment whose file is missing (`crate::assemble`). A file whose scope the
/// session has no key for (`$team` for a session with no team) is absent in
/// the same way.
///
/// # Errors
///
/// A database read failure, or a reference the resolver refuses.
pub async fn resolve_virtual_fragments<'a>(
    extensions: impl IntoIterator<Item = &'a AssemblyExtension>,
    db: &Database,
    scope: ScopeContext,
    ah_lib: &AhLib,
) -> anyhow::Result<BTreeMap<String, String>> {
    let references = virtual_fragment_references(extensions);
    let mut files = BTreeMap::new();
    if references.is_empty() {
        return Ok(files);
    }
    // The host base is irrelevant: only `ah-db://` references are resolved
    // here, never a plain path.
    let resolver = FileRefResolver::for_database(db, scope, ah_lib, std::path::Path::new("/"));
    for reference in references {
        if let Some(file) = resolver
            .resolve(&reference)
            .await
            .with_context(|| format!("reading the virtual file '{reference}'"))?
        {
            files.insert(reference, file.content);
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an `ah-db://` reference is a virtual file: a payload path, an
    /// `ah-lib://` asset and a malformed reference are not.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_only_ah_db_references_are_virtual_files() {
        assert!(is_virtual_file("ah-db://$org/prompts/rules.md"));
        assert!(is_virtual_file("ah-db://$team/rules.md"));
        assert!(!is_virtual_file("prompts/rules.md"));
        assert!(!is_virtual_file(
            "ah-lib://roles/fragments/session-capabilities.md"
        ));
        assert!(!is_virtual_file("ah-db://$tenant/rules.md"));
    }
}
