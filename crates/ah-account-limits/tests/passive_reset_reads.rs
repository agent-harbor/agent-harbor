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
//! `llm-api-proxy/tests/account_limits_recording.rs`). The guard catches what
//! those cannot: a new code path that sends the call in a situation no test
//! drives. It reads the code that makes provider requests on behalf of the
//! account-limits campaign, ignoring comments, and refuses every literal
//! that names the claim or list paths, and the opt-in header anywhere but
//! its one defining constant (whose only use drops it). The agent-screen
//! collector's collection-mode allow-lists are checked too: a claim the
//! driven agent attempted would be refused there. No mock is involved.

use std::path::{Path, PathBuf};

use ah_account_limits::screens::{
    AllowedRequest, CLAUDE_CODE_ALLOW_LIST, CODEX_ALLOW_LIST, GEMINI_CLI_ALLOW_LIST,
};

/// The literals no request-making code of the campaign may contain.
const FORBIDDEN: &[&str] = &[
    // Claude's claim.
    "reset_rate_limits",
    // Codex's list and claim.
    "rate-limit-reset-credits",
    "/consume",
    // Codex's Luna Reserve opt-in, outside its defining constant.
    "x-openai-codex-luna-reserve",
];

/// The one line allowed to name the opt-in: the constant the collectors'
/// request builder uses to **drop** it (`api_collectors.rs`).
const OPT_IN_DEFINITION: &str =
    "pub const CODEX_LUNA_RESERVE_HEADER: &str = \"x-openai-codex-luna-reserve\";";

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `.rs` file under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// The code lines of `text`: comments dropped, and the test modules of a
/// source file too (a test may name what it proves is never sent).
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let end = text.find("#[cfg(test)]").unwrap_or(text.len());
    text[..end]
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim()))
        .filter(|(_, line)| !line.starts_with("//") && !line.starts_with("///"))
}

/// AL27: no request-making source of the campaign names a claim or list
/// path of either provider, or sends the reserve opt-in. Negative control:
/// the guard does see the opt-in's defining line, so a scan that read
/// nothing cannot pass.
#[test]
fn test_al27_no_collector_or_proxy_path_claims_lists_or_reserves_a_reset() {
    let roots = [
        "crates/ah-account-limits/src",
        "crates/llm-api-proxy/src/account_limits.rs",
        "crates/llm-api-proxy/src/mitm.rs",
        "crates/ah-rest-server/src/account_limits",
        "crates/ah-cli/src/daemon/agent_screen_collector.rs",
        "crates/ah-cli/src/daemon/browser_page_collector.rs",
    ];
    let mut files = Vec::new();
    for root in roots {
        let path = workspace().join(root);
        if path.is_dir() {
            rust_files(&path, &mut files);
        } else {
            assert!(path.is_file(), "{} exists", path.display());
            files.push(path);
        }
    }
    let mut definitions = 0;
    let mut violations = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("read a source file");
        for (number, line) in code_lines(&text) {
            if line == OPT_IN_DEFINITION {
                definitions += 1;
                continue;
            }
            for forbidden in FORBIDDEN {
                if line.contains(forbidden) {
                    violations.push(format!("{}:{number}: {forbidden}", file.display()));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "claim, list or reserve literals: {violations:#?}"
    );
    assert_eq!(definitions, 1, "the scan read the collectors' source");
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
        for forbidden in ["reset_rate_limits", "rate-limit-reset-credits", "consume"] {
            assert!(!request.path.contains(forbidden), "{request:?}");
        }
    }
    // Claude Code's and Codex's lists are their usage GETs alone.
    for request in CLAUDE_CODE_ALLOW_LIST.iter().chain(CODEX_ALLOW_LIST) {
        assert_eq!(request.method, "GET", "{request:?}");
    }
}
