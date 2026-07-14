// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Version extraction for installed agent directories.
//!
//! Nix installs agents under store paths shaped like
//! `<hash>-<tool>-<version>`, while DIY and Windows installations may use a
//! directory whose final component is the version itself. The build-generated
//! compatibility matrices and their tests share this parser so archive keys
//! never accidentally include a Nix store hash.

use std::path::Path;

/// Extract the archive version key from an installed agent directory.
pub fn version_from_install_dir(install_dir: &Path, tool_slug: &str) -> Option<String> {
    let name = install_dir.file_name()?.to_str()?;
    let nix_marker = format!("-{tool_slug}-");

    if let Some((_, version)) = name.rsplit_once(&nix_marker) {
        if !version.is_empty() {
            return Some(version.to_string());
        }
        return None;
    }

    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::version_from_install_dir;
    use std::path::Path;

    #[test]
    fn extracts_versions_from_nix_store_agent_paths() {
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/03298cga458lh8qqkhixahnfdrpyw0sw-claude-code-2.1.181"),
                "claude-code",
            )
            .as_deref(),
            Some("2.1.181")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/jqws0d2i287zg2qms4zz6w1fdhis21pq-codex-0.137.0"),
                "codex",
            )
            .as_deref(),
            Some("0.137.0")
        );
    }

    #[test]
    fn preserves_plain_version_directories() {
        assert_eq!(
            version_from_install_dir(Path::new("/opt/agent-versions/2.1.181"), "claude-code")
                .as_deref(),
            Some("2.1.181")
        );
        assert_eq!(
            version_from_install_dir(Path::new("/opt/agent-versions/v0.16.1-acp"), "claude-code",)
                .as_deref(),
            Some("v0.16.1-acp")
        );
    }
}
