// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Version extraction for installed agent directories.
//!
//! Nix installs agents under store paths shaped like
//! `<hash>-<nix-stem>-<version>`, while DIY and Windows installations may use a
//! directory whose final component is the version itself. The build-generated
//! compatibility matrices and their tests share this parser so archive keys
//! never accidentally include a Nix store hash.
//!
//! The Nix store-path stem is NOT always the agent slug used for archive
//! directories. npm-packaged agents are published under a package name that
//! differs from the agent slug (`gemini` -> `gemini-cli`,
//! `qwen` -> `qwen-code`), so the store path reads `<hash>-gemini-cli-<ver>`
//! even though the archive slug is `gemini`. Splitting on the slug marker
//! (`-gemini-`) would then yield `cli-<ver>` instead of `<ver>`. To stay
//! correct we split on the Nix PACKAGE STEM (via [`nix_stem_for_slug`]) while
//! callers keep passing the agent slug they use for archive paths.

use std::path::Path;

/// Map an agent slug to the stem that appears in its Nix store path.
///
/// npm-packaged agents whose upstream package name differs from the agent slug
/// are mapped explicitly; every other agent (`claude-code`, `codex`,
/// `opencode`, `goose`, `copilot`, ...) uses its slug verbatim.
fn nix_stem_for_slug(tool_slug: &str) -> &str {
    match tool_slug {
        "gemini" => "gemini-cli",
        "qwen" => "qwen-code",
        // Cursor's Nix package (`pkgs.cursor-cli`) stems the store path as
        // `cursor-cli`, so `<hash>-cursor-cli-<version>` must split on the
        // `-cursor-cli-` marker (the archive slug stays `cursor`).
        "cursor" => "cursor-cli",
        other => other,
    }
}

/// Extract the archive version key from an installed agent directory.
///
/// `tool_slug` is the agent slug used for archive directories; the Nix
/// store-path marker is derived from it via [`nix_stem_for_slug`] so npm agents
/// whose package name differs from the slug still parse correctly.
pub fn version_from_install_dir(install_dir: &Path, tool_slug: &str) -> Option<String> {
    let name = install_dir.file_name()?.to_str()?;
    let nix_marker = format!("-{}-", nix_stem_for_slug(tool_slug));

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
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-opencode-1.17.18"),
                "opencode",
            )
            .as_deref(),
            Some("1.17.18")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-goose-1.12.0"),
                "goose",
            )
            .as_deref(),
            Some("1.12.0")
        );
    }

    /// Regression guard for the M4/M5 version-key bug: npm agents whose Nix
    /// package stem differs from the archive slug (`gemini` -> `gemini-cli`,
    /// `qwen` -> `qwen-code`). Splitting on the bare slug marker (`-gemini-`)
    /// used to yield `cli-<ver>` / `code-<ver>`; the parser must split on the
    /// package stem and return the pure version so the archive lookup resolves
    /// `agent-requests/<slug>/<ver>`.
    #[test]
    fn extracts_versions_for_npm_agents_with_divergent_nix_stems() {
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/cccccccccccccccccccccccccccccccc-gemini-cli-0.50.0"),
                "gemini",
            )
            .as_deref(),
            Some("0.50.0")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/dddddddddddddddddddddddddddddddd-gemini-cli-0.43.0"),
                "gemini",
            )
            .as_deref(),
            Some("0.43.0")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-qwen-code-0.19.9"),
                "qwen",
            )
            .as_deref(),
            Some("0.19.9")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/ffffffffffffffffffffffffffffffff-qwen-code-0.16.0"),
                "qwen",
            )
            .as_deref(),
            Some("0.16.0")
        );
    }

    /// amp (Sourcegraph) versions carry a `-g<sha>` suffix
    /// (`0.0.<epoch>-g<sha>`). The nix package stem is `amp` (== the archive
    /// slug), so no `nix_stem_for_slug` remap is needed; the parser must split
    /// on the LAST `-amp-` marker and return the full epoch+sha version intact
    /// (the version itself contains no `-amp-` substring).
    #[test]
    fn extracts_versions_for_amp_with_git_suffix() {
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/gggggggggggggggggggggggggggggggg-amp-0.0.1784391370-g49c6a1"),
                "amp",
            )
            .as_deref(),
            Some("0.0.1784391370-g49c6a1")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/hhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhh-amp-0.0.1783715322-g80d9f1"),
                "amp",
            )
            .as_deref(),
            Some("0.0.1783715322-g80d9f1")
        );
    }

    /// Cursor (`cursor-agent`) versions are the full Cursor lab build id
    /// (`<date>-<time>-<sha>`, e.g. `2026.06.19-20-24-33-653a7fb`). The Nix
    /// package stem is `cursor-cli` (NOT the `cursor` archive slug), so the
    /// parser must split on the `-cursor-cli-` marker and return the full build
    /// id intact — the version itself carries embedded `-` separators.
    #[test]
    fn extracts_versions_for_cursor_with_cli_stem() {
        assert_eq!(
            version_from_install_dir(
                Path::new(
                    "/nix/store/zphhprqmgsdarfgrk9la7z1qlsnm39vi-cursor-cli-2026.06.19-20-24-33-653a7fb"
                ),
                "cursor",
            )
            .as_deref(),
            Some("2026.06.19-20-24-33-653a7fb")
        );
        assert_eq!(
            version_from_install_dir(
                Path::new("/nix/store/iiiiiiiiiiiiiiiiiiiiiiiiiiiiiiii-cursor-cli-2026.05.01-11-22-33-abcdef0"),
                "cursor",
            )
            .as_deref(),
            Some("2026.05.01-11-22-33-abcdef0")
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
