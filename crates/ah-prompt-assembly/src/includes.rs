// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prompt references and the `ah-lib:include` marker.
//!
//! Base prompts and role prompts are `ah-lib` prompt assets (or files a
//! configuration names in their place). This module loads one reference
//! through the overlay chain and expands the one-pass include markers in it
//! (`specs/Configuration.md` § "Shared Fragments In Role Prompts").

use ah_file_ref::FileRef;
use ah_lib_loader::AhLib;

/// Load one configured prompt reference.
///
/// # Errors
///
/// Fails on an unparseable reference, a missing asset or file, and an
/// `ah-db://` virtual file, which a launcher cannot resolve without an
/// organization context.
///
/// Routed through [`FileRef`] rather than string-matched, so an `ah-lib://`
/// value gets that scheme's traversal guard (`../` is refused at parse time)
/// and an unrecognised `ah-…://` scheme fails closed instead of being read as
/// a relative path.
pub fn load_reference(reference: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    match FileRef::parse(reference)
        .map_err(|error| anyhow::anyhow!("invalid prompt reference '{reference}': {error}"))?
    {
        // `load_path` takes the whole ah-lib-relative path, so an asset at the
        // root of ah-lib (the base prompts, `AH-lite-system-prompt.md`) resolves
        // like one under a category directory.
        FileRef::Lib { path } => ah_lib
            .load_path(&path)
            .map_err(|error| anyhow::anyhow!("failed to load prompt '{reference}': {error}")),
        FileRef::Plain(path) => std::fs::read_to_string(&path)
            .map_err(|error| anyhow::anyhow!("failed to read prompt '{path}': {error}")),
        FileRef::Db { .. } => anyhow::bail!(
            "prompt reference '{reference}' names an ah-db:// virtual file, which a \
             launcher cannot resolve without an organization context; use a path or an \
             ah-lib:// asset"
        ),
    }
}

/// The marker a role prompt uses to pull in a shared fragment:
/// `<!-- ah-lib:include roles/fragments/<name>.md -->`.
///
/// An HTML comment rather than a brace placeholder, for two reasons measured
/// rather than preferred. The twelve role prompts are Markdown documents that
/// the docs tooling renders and `markdownlint` checks, and a comment is
/// invisible to both; and `{{...}}` is already the spelling the *workflow*
/// templates use for variables substituted by
/// `packages/workflow-sdk`'s `renderTemplate`, so reusing it here would make
/// one spelling mean two mechanisms in two neighbouring asset trees.
pub const INCLUDE_OPEN: &str = "<!-- ah-lib:include ";
/// The marker's closing delimiter.
const INCLUDE_CLOSE: &str = " -->";

/// Expand every `ah-lib:include` marker in a role prompt, once.
///
/// ## Why this exists at all
///
/// Six roles times two tiers is twelve prompts, and what being a session makes
/// possible belongs in every one of them. There was no include mechanism for
/// role prompts, so the alternative was twelve hand-maintained copies — and
/// that alternative was *tried*: the campaign that wrote this text added it to
/// `roles/implementation/` by hand as a stopgap, and by the time the other five
/// roles were reached two of the three commands the stopgap named were already
/// wrong. `ah-lib/workflows/fragments/` is the existing precedent for shared
/// prompt text; this is the same idea at the one reader role prompts have.
///
/// ## One pass, deliberately
///
/// A fragment may not itself include. Expansion runs once over the role
/// prompt's own text, and a marker that survives — which can only be a marker
/// *inside a fragment* — is an error rather than a second round. Recursion
/// would need a cycle guard and a depth bound to be safe, and the thing it
/// would buy is a fragment tree nobody has asked for. The refusal says which
/// fragment carried the nested marker, so the mistake is one message rather
/// than a mystery.
///
/// ## A missing fragment refuses rather than degrades
///
/// The point of the fragment is that the agent is told something it would
/// otherwise never learn. A prompt delivered with the marker dropped, or with
/// the marker left in as literal text, is a prompt that looks configured and
/// is not — the exact failure `--role` itself exists to prevent
/// (`specs/Configuration.md` § "Fallback Behavior"). So an unresolvable
/// fragment fails the launch, the same way
/// `ah-lib/loops/program/workspace.ts`'s `readLoopDesignGuidance` throws
/// rather than authoring a program from a prompt with its design guidance cut
/// out.
///
/// # Errors
///
/// Returns an error when a marker is unterminated, names something other than
/// a path under `ah-lib`, cannot be loaded through the overlay chain, resolves
/// to empty text, or itself contains a marker.
pub fn expand_includes(text: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(INCLUDE_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + INCLUDE_OPEN.len()..];
        let end = after.find(INCLUDE_CLOSE).ok_or_else(|| {
            anyhow::anyhow!(
                "an `{}` marker is never closed with `{INCLUDE_CLOSE}`",
                INCLUDE_OPEN.trim()
            )
        })?;
        let reference = after[..end].trim();
        let fragment = load_fragment(reference, ah_lib)?;
        anyhow::ensure!(
            !fragment.contains(INCLUDE_OPEN),
            "the fragment '{reference}' itself carries an include marker, and expansion is one \
             pass: a fragment is shared prompt text, not a tree of them"
        );
        out.push_str(fragment.trim_end());
        rest = &after[end + INCLUDE_CLOSE.len()..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Load one fragment named by an include marker.
///
/// The reference is an `ah-lib`-relative path (`roles/fragments/<name>.md`),
/// routed through [`FileRef`] with the `ah-lib://` scheme supplied here. That
/// is not decoration: it is what applies the scheme's traversal guard, so a
/// marker cannot name `../../../etc/passwd`, and it is what keeps a marker from
/// reading an arbitrary absolute path off the launching machine. A role prompt
/// is an *overridable asset* — a project drops its own into an overlay — so the
/// text that drives this function is not necessarily text this repository
/// wrote.
fn load_fragment(reference: &str, ah_lib: &AhLib) -> anyhow::Result<String> {
    anyhow::ensure!(
        !reference.is_empty(),
        "an `{}` marker names no fragment",
        INCLUDE_OPEN.trim()
    );
    anyhow::ensure!(
        !reference.contains("://"),
        "an include marker names an ah-lib-relative path such as \
         `roles/fragments/session-capabilities.md`, and '{reference}' names a URI: the marker \
         resolves through the ah-lib overlay chain and nothing else, so a scheme here would be \
         a second resolution rule for one spelling"
    );
    let text = load_reference(&format!("ah-lib://{reference}"), ah_lib)
        .map_err(|error| anyhow::anyhow!("include '{reference}': {error}"))?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "the fragment '{reference}' is empty, so including it would silently drop the section \
         it is supposed to carry"
    );
    Ok(text)
}

#[cfg(test)]
mod tests {
    //! The include expansion's cells, moved here from `ah-cli` with the
    //! expansion.

    use super::*;

    /// Expansion is one pass over the role prompt's own text, it refuses
    /// everything it cannot resolve, and it refuses a marker that tries to
    /// leave the `ah-lib` tree.
    ///
    /// Six rows in one cell because they are one contract, and the three
    /// refusals are the half that matters: a role prompt is an *overridable*
    /// asset, so the text driving [`expand_includes`] is not necessarily text
    /// this repository wrote. The "degrades" rows are what make the whole
    /// mechanism worth more than twelve copies — a marker silently dropped, or
    /// left in as literal text, is a prompt that looks configured and is not,
    /// which is the failure `--role` itself exists to prevent.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_an_include_marker_is_expanded_once_and_refuses_what_it_cannot_resolve() {
        let ah_lib = AhLib::default();

        // 1. A marker is replaced by the fragment, in place, with the
        //    surrounding text kept.
        let expanded = expand_includes(
            "# Head\n\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n\n# Tail\n",
            &ah_lib,
        )
        .expect("the built-in lite fragment resolves");
        assert!(
            expanded.starts_with("# Head\n"),
            "text before the marker must survive: {expanded}"
        );
        assert!(
            expanded.trim_end().ends_with("# Tail"),
            "text after the marker must survive: {expanded}"
        );
        assert!(
            expanded.contains("ah agent command fork"),
            "the fragment's text must be what replaced the marker: {expanded}"
        );
        assert!(
            !expanded.contains(INCLUDE_OPEN),
            "no marker may survive expansion: {expanded}"
        );

        // 2. Two markers in one document are both expanded — a loop, not a
        //    single `find`.
        let twice = expand_includes(
            "<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\nmiddle\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n",
            &ah_lib,
        )
        .expect("both markers resolve");
        assert_eq!(
            twice.matches("ah agent command fork").count(),
            2,
            "each marker is its own expansion: {twice}"
        );

        // 3. Text with no marker is returned unchanged, so the expansion is
        //    inert for a prompt that does not use it.
        let plain = "# Just a prompt\n\nNo markers here.\n";
        assert_eq!(
            expand_includes(plain, &ah_lib).expect("no marker is not an error"),
            plain
        );

        // 4. A fragment that does not exist REFUSES. Degrading here is the
        //    whole defect: the launch would deliver a prompt missing the
        //    section the marker exists to carry.
        let missing = expand_includes(
            "<!-- ah-lib:include roles/fragments/not-a-file.md -->",
            &ah_lib,
        )
        .expect_err("an unresolvable fragment must refuse");
        let missing = format!("{missing:#}");
        assert!(
            missing.contains("roles/fragments/not-a-file.md"),
            "the refusal must name the fragment it could not load: {missing}"
        );

        // 5. An unterminated marker refuses rather than swallowing the rest of
        //    the document into a path.
        let unterminated = expand_includes(
            "<!-- ah-lib:include roles/fragments/session-capabilities-lite.md\n\nmore prose\n",
            &ah_lib,
        )
        .expect_err("an unterminated marker must refuse");
        assert!(
            format!("{unterminated:#}").contains("never closed"),
            "the refusal must say the marker is unterminated: {unterminated:#}"
        );

        // 6. A marker cannot climb out of the ah-lib tree, nor name a URI of
        //    its own. Both are refused at parse time by the `ah-lib://`
        //    scheme's own guard rather than by a string check here, which is
        //    why the marker is routed through `FileRef` instead of being joined
        //    onto a path.
        let traversal = expand_includes("<!-- ah-lib:include ../../../etc/passwd -->", &ah_lib)
            .expect_err("a traversing marker must refuse");
        assert!(
            format!("{traversal:#}").contains("passwd"),
            "the refusal must name what was asked for: {traversal:#}"
        );
        let scheme = expand_includes("<!-- ah-lib:include file:///etc/passwd -->", &ah_lib)
            .expect_err("a marker naming a URI must refuse");
        assert!(
            format!("{scheme:#}").contains("names a URI"),
            "the refusal must say why a scheme is not accepted: {scheme:#}"
        );
    }

    /// A fragment that itself carries an include marker is refused, naming the
    /// fragment.
    ///
    /// Driven through an **overlay**, because the built-in fragments do not nest
    /// and cannot be made to from inside the test — and a role prompt is an
    /// overridable asset, so a project dropping its own fragment into an
    /// overlay is exactly how a nested marker would arrive in production. This
    /// is the one row of [`expand_includes`]'s contract that no assertion over
    /// the shipped files can reach: with the guard removed the marker survives
    /// into the delivered prompt as literal text, which is the "looks
    /// configured and is not" failure the whole mechanism exists to prevent.
    ///
    /// @tag ah-prompt-assembly
    /// @tag unit
    #[test]
    fn test_a_fragment_that_nests_an_include_is_refused() {
        let overlay = tempfile::tempdir().expect("tempdir");
        let fragments = overlay.path().join("roles/fragments");
        std::fs::create_dir_all(&fragments).expect("create the overlay's fragment directory");
        std::fs::write(
            fragments.join("nesting.md"),
            "## Nesting\n\n<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n",
        )
        .expect("write a nesting fragment");
        let ah_lib = AhLib::new(None, Some(overlay.path().to_path_buf()));
        // The premise: the overlay really is being read, or the refusal below
        // would be about a missing file instead of about nesting.
        assert!(
            ah_lib
                .load_category_asset("roles/fragments", "nesting.md")
                .expect("the overlay's fragment resolves")
                .contains("Nesting"),
            "the overlay must be the one answering"
        );
        let error = expand_includes(
            "<!-- ah-lib:include roles/fragments/nesting.md -->",
            &ah_lib,
        )
        .expect_err("a fragment that nests an include must be refused");
        let error = format!("{error:#}");
        assert!(
            error.contains("roles/fragments/nesting.md"),
            "the refusal must name the fragment that nested: {error}"
        );
        assert!(
            error.contains("one pass"),
            "the refusal must say why: {error}"
        );
    }
}
