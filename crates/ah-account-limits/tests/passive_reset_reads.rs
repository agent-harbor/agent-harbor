// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Banked resets are read, never reserved or claimed (milestone AL27;
//! `specs/Account-Limits-Dashboard.md` § "Banked resets";
//! `specs/Credentials-Management.md` `MAS-INV22`).
//!
//! Both providers that bank resets have a claim call beside the passive
//! read: Codex's `POST …/rate-limit-reset-credits/consume` (with the
//! `x-openai-codex-luna-reserve` opt-in on its usage GET) and Claude's
//! `POST /api/organizations/{orgId}/reset_rate_limits`. No collector, proxy
//! path or scheduler of the account-limits campaign may issue either, list
//! the credits (CRED-SEL OD-33: the list joins only after probe P4), or send
//! the opt-in. The claim belongs to account selection.
//!
//! This is a source guard, not a runtime test: the runtime proofs are the
//! collector and proxy tests that assert what reached the fixture provider
//! (`e2e_al27_*` in `tests/api_collectors.rs` and in
//! `llm-api-proxy/tests/account_limits_recording.rs`, and the collection
//! mode test in `llm-api-proxy/tests/collection_mode.rs`). The guard catches
//! what those cannot: a new code path that sends the call in a situation no
//! test drives. It reads every source that makes provider requests on behalf
//! of the account-limits campaign or serves its readings (the whole
//! `ah-account-limits` library, the whole proxy, the server's account-limits
//! modules, the daemon's collectors, the selection snapshot and the browser
//! usage runtime the browser-page collector runs), ignoring comments and
//! `#[cfg(test)]` modules (and only those: anything after a test module is
//! read again), and refuses every fragment that names the claim or list
//! paths or the opt-in, anywhere but the opt-in's one defining constant and
//! the remote proxy's refusal list. The browser usage runtime must not click
//! or type either. The agent-screen collector's collection-mode allow-lists
//! are checked too: a claim the driven agent attempted would be refused
//! there. No mock is involved.

use std::path::{Path, PathBuf};

use ah_account_limits::screens::{
    AllowedRequest, CLAUDE_CODE_ALLOW_LIST, CODEX_ALLOW_LIST, GEMINI_CLI_ALLOW_LIST,
};

/// The fragments no code line of the scanned sources may contain. They are
/// fragments rather than whole paths so that a path split across two
/// literals, or a differently spelled header or Codex app-server field,
/// still trips the guard.
const FORBIDDEN: &[&str] = &[
    // Claude's claim (`reset_rate_limits`).
    "reset_rate_limit",
    // Codex's list and claim (`rate-limit-reset-credits[/consume]`).
    "reset-credits",
    "/consume",
    // Codex's Luna Reserve opt-in: the header, and the app-server field
    // (`supports_luna_reserve`, `supportsLunaReserve`) that makes Codex
    // send it.
    "luna-reserve",
    "luna_reserve",
    "LunaReserve",
];

/// What the browser usage runtime additionally must never do: it reads a
/// page and its JSON, and never presses a control such as a "use reset"
/// button (its own module comment: "never calls browser.type or
/// browser.click").
const FORBIDDEN_IN_PAGE: &[&str] = &[".click(", "browser.type", ".submit(", "dispatchEvent"];

/// The one line allowed to name the opt-in: the constant that the
/// collectors' request builder and collection mode use to **drop** it
/// (`ah-account-limits/src/screens/allow_list.rs`).
const OPT_IN_DEFINITION: &str =
    "pub const CODEX_LUNA_RESERVE_HEADER: &str = \"x-openai-codex-luna-reserve\";";

/// Lines allowed to name a claim path, each in one file and exactly once:
/// the remote proxy's refusal list (`KNOWN_MINTING`), which names the claims
/// in order to refuse them.
const REFUSAL_LIST_LINES: &[(&str, &str)] = &[
    (
        "crates/llm-api-proxy/src/remote/path_policy.rs",
        "\"/api/organizations/00000000-0000-0000-0000-000000000000/reset_rate_limits\",",
    ),
    (
        "crates/llm-api-proxy/src/remote/path_policy.rs",
        "\"/backend-api/wham/rate-limit-reset-credits/consume\",",
    ),
];

/// The scanned roots, relative to the workspace: a directory is read
/// recursively.
const ROOTS: &[&str] = &[
    "crates/ah-account-limits/src",
    "crates/llm-api-proxy/src",
    "crates/ah-rest-server/src/account_limits",
    "crates/ah-rest-server/src/handlers/account_limits.rs",
    "crates/ah-cli/src/daemon",
    "crates/ah-cli/src/credentials/status.rs",
    "crates/ah-cli/src/browser_usage_runtime.js",
    "crates/ah-credentials/src/account_limits",
];

/// The browser usage runtime (`ah browser run-script`'s `ahBrowserUsage`).
const PAGE_RUNTIME: &str = "crates/ah-cli/src/browser_usage_runtime.js";

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `.rs` and `.js` file under `dir`.
fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            source_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs" || extension == "js") {
            out.push(path);
        }
    }
}

/// The code lines of `text`, numbered from 1 and trimmed: comment lines are
/// dropped, and so is each `#[cfg(test)]` module (an attribute line followed
/// by a `mod … {` line), up to its closing brace, since a test may name what
/// it proves is never sent. Every other line is kept, including those after
/// a test module and any other `#[cfg(test)]` item. A test module whose end
/// is not found is an error, so the scanner never skips to the end of a file
/// silently.
fn code_lines(text: &str) -> Result<Vec<(usize, &str)>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim();
        let opens_test_module = line == "#[cfg(test)]"
            && lines.get(index + 1).is_some_and(|next| {
                let next = next.trim();
                (next.starts_with("mod ")
                    || next.starts_with("pub mod ")
                    || next.starts_with("pub(crate) mod "))
                    && next.ends_with('{')
            });
        if opens_test_module {
            // rustfmt closes a block with a `}` line at the indentation of
            // the line that opened it (counting braces would trip on the
            // braces of string and character literals).
            let header = lines[index + 1];
            let indent = &header[..header.len() - header.trim_start().len()];
            let closing = format!("{indent}}}");
            let end = lines[index + 2..]
                .iter()
                .position(|module_line| module_line.trim_end() == closing)
                .map(|offset| index + 2 + offset)
                .ok_or_else(|| format!("line {}: a test module never ends", index + 1))?;
            index = end + 1;
            continue;
        }
        let block_comment = line.starts_with("/*")
            || line.starts_with("* ")
            || line.starts_with("*/")
            || line == "*";
        if !line.starts_with("//") && !block_comment {
            kept.push((index + 1, line));
        }
        index += 1;
    }
    Ok(kept)
}

/// The violations of one source `text` at `relative` (its workspace path),
/// and how many times it holds the opt-in's definition and each refusal-list
/// line.
fn scan(relative: &str, text: &str) -> (Vec<String>, usize, Vec<usize>) {
    let mut violations = Vec::new();
    let mut definitions = 0;
    let mut refusal_lines = vec![0; REFUSAL_LIST_LINES.len()];
    let lines = match code_lines(text) {
        Ok(lines) => lines,
        Err(error) => return (vec![format!("{relative}: {error}")], 0, refusal_lines),
    };
    let page = relative == PAGE_RUNTIME;
    for (number, line) in lines {
        if line == OPT_IN_DEFINITION {
            definitions += 1;
            continue;
        }
        if let Some(allowed) = REFUSAL_LIST_LINES
            .iter()
            .position(|(file, allowed)| *file == relative && *allowed == line)
        {
            refusal_lines[allowed] += 1;
            continue;
        }
        let page_forbidden = if page { FORBIDDEN_IN_PAGE } else { &[] };
        for forbidden in FORBIDDEN.iter().chain(page_forbidden) {
            if line.contains(forbidden) {
                violations.push(format!("{relative}:{number}: {forbidden}"));
            }
        }
    }
    (violations, definitions, refusal_lines)
}

/// The guard's own scanner: what a source puts after an early
/// `#[cfg(test)]` item or after its test module is still read (an earlier
/// scanner stopped at the first `#[cfg(test)]` and so left most of
/// `api_collectors.rs` and `mitm.rs` unread), a test module is skipped, a
/// split path is caught by its fragment, and an unterminated test module
/// fails instead of hiding the rest of the file.
#[test]
fn test_al27_the_source_guard_reads_past_test_items_and_modules() {
    let text = r#"
#[cfg(test)]
use std::fmt;
const A: &str = "/api/organizations/x/reset_rate_limits";
#[cfg(test)]
mod tests {
    fn f() { let _ = "reset_rate_limits"; }
}
// a comment naming /consume is fine
const B: &str = concat!("/backend-api/wham/rate-limit-", "reset-credits");
const C: &str = "x-openai-codex-luna-reserve";
"#;
    let (violations, definitions, _) = scan("crates/example/src/lib.rs", text);
    assert_eq!(definitions, 0);
    let lines: Vec<&str> = violations
        .iter()
        .map(|violation| violation.split(':').nth(1).unwrap_or_default())
        .collect();
    assert_eq!(lines, ["4", "10", "11"], "{violations:#?}");

    let (violations, _, _) = scan(
        "crates/example/src/lib.rs",
        "#[cfg(test)]\nmod tests {\n    fn f() {\n",
    );
    assert_eq!(violations.len(), 1, "{violations:#?}");
    assert!(violations[0].contains("never ends"), "{violations:#?}");

    // The page runtime may not press a control.
    let (violations, _, _) = scan(PAGE_RUNTIME, "button.click();\n");
    assert_eq!(violations.len(), 1, "{violations:#?}");
    let (violations, _, _) = scan("crates/example/src/lib.rs", "button.click();\n");
    assert!(
        violations.is_empty(),
        "only the page runtime: {violations:#?}"
    );
    // A refusal-list line is allowed only in its own file.
    let (violations, _, refusals) = scan("crates/example/src/lib.rs", REFUSAL_LIST_LINES[0].1);
    assert_eq!(violations.len(), 1, "{violations:#?}");
    assert_eq!(refusals, vec![0; REFUSAL_LIST_LINES.len()]);
}

/// AL27: no request-making source of the campaign names a claim or list
/// path of either provider or the reserve opt-in, and the browser usage
/// runtime presses nothing. Negative controls: the scan sees the opt-in's
/// defining line exactly once, and each refusal-list line exactly once, so
/// a scan that read nothing (or a stale exemption) cannot pass.
#[test]
fn test_al27_no_collector_or_proxy_path_claims_lists_or_reserves_a_reset() {
    let mut files = Vec::new();
    for root in ROOTS {
        let path = workspace().join(root);
        if path.is_dir() {
            source_files(&path, &mut files);
        } else {
            assert!(path.is_file(), "{} exists", path.display());
            files.push(path);
        }
    }
    let base = workspace().canonicalize().expect("the workspace");
    let mut definitions = 0;
    let mut refusal_lines = vec![0; REFUSAL_LIST_LINES.len()];
    let mut violations = Vec::new();
    let mut scanned_page = false;
    for file in &files {
        let text = std::fs::read_to_string(file).expect("read a source file");
        let canonical = file.canonicalize().expect("a source path");
        let relative = canonical
            .strip_prefix(&base)
            .expect("a workspace source")
            .to_string_lossy()
            .replace('\\', "/");
        scanned_page |= relative == PAGE_RUNTIME;
        let (found, defined, refusals) = scan(&relative, &text);
        violations.extend(found);
        definitions += defined;
        for (total, count) in refusal_lines.iter_mut().zip(refusals) {
            *total += count;
        }
    }
    assert!(
        violations.is_empty(),
        "claim, list, reserve or page-control fragments: {violations:#?}"
    );
    assert_eq!(definitions, 1, "the scan read the collectors' source");
    assert_eq!(
        refusal_lines,
        vec![1; REFUSAL_LIST_LINES.len()],
        "each refusal-list line is still there, once"
    );
    assert!(scanned_page, "the browser usage runtime was read");
}

/// AL27: the collection mode an agent's usage screen runs under (AL19)
/// allows no claim: every allowed request is a known read, and none is a
/// claim or a list of either provider, so a driven agent's attempt to spend
/// a reset is refused locally.
#[test]
fn test_al27_the_agent_screen_allow_lists_allow_no_claim() {
    let lists: [&[AllowedRequest]; 3] = [
        CLAUDE_CODE_ALLOW_LIST,
        CODEX_ALLOW_LIST,
        GEMINI_CLI_ALLOW_LIST,
    ];
    for request in lists.iter().flat_map(|list| list.iter()) {
        for forbidden in ["reset_rate_limit", "reset-credits", "consume"] {
            assert!(!request.path.contains(forbidden), "{request:?}");
        }
    }
    // Claude Code's and Codex's lists are their usage GETs alone.
    for request in CLAUDE_CODE_ALLOW_LIST.iter().chain(CODEX_ALLOW_LIST) {
        assert_eq!(request.method, "GET", "{request:?}");
    }
}
