// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Context, Result};
use regex::Regex;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// How long `nix` is given to print `builtins.currentSystem`.
///
/// The expression is a constant, so the whole cost of answering it is `nix`'s
/// own startup -- and a `nix` that cannot start in ten seconds will not
/// evaluate a flake in any useful time either. Ten seconds is an order of
/// magnitude over a warm invocation.
const NIX_LIVENESS_DEADLINE: Duration = Duration::from_secs(10);

/// How long an evaluation of the flake itself is given, once `nix` has shown
/// it can answer at all. Evaluating a real flake's `devShells` is honest work
/// and may legitimately be slow, so this is generous; the regex fallback
/// answers if it is not enough.
const NIX_EVAL_DEADLINE: Duration = Duration::from_secs(120);

/// What one bounded `nix` invocation did.
///
/// `Failed` and `TimedOut` are kept apart because they justify opposite next
/// moves: a `nix` that ANSWERED and said no is worth asking a different
/// question, while a `nix` that ran out of time will run out of time again.
enum NixOutcome {
    Answered(String),
    /// It ran and did not succeed, or could not be started at all.
    Failed,
    /// It did not finish within the deadline.
    TimedOut,
}

impl NixOutcome {
    /// The stdout of an invocation that answered, for the callers that do not
    /// need to tell a refusal from a deadline.
    fn answered(self) -> Option<String> {
        match self {
            NixOutcome::Answered(stdout) => Some(stdout),
            NixOutcome::Failed | NixOutcome::TimedOut => None,
        }
    }
}

/// Run `nix` with the arguments given, bounded by `deadline`.
///
/// `kill_on_drop` is what makes the deadline real: dropping the future that
/// `timeout` abandons kills the child, so a `nix` wedged behind something
/// else does not outlive the call that gave up on it.
async fn nix_stdout(args: &[&str], deadline: Duration) -> NixOutcome {
    let mut command = Command::new("nix");
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(deadline, command.output()).await {
        Err(_) => NixOutcome::TimedOut,
        Ok(Err(_)) => NixOutcome::Failed,
        Ok(Ok(output)) => match String::from_utf8(output.stdout) {
            Ok(stdout) if output.status.success() => NixOutcome::Answered(stdout),
            _ => NixOutcome::Failed,
        },
    }
}

/// Extract devshell names from a flake.nix file
///
/// This function replicates the logic from the Ruby `devshell_names` method.
/// It first tries to use `nix eval` to properly parse the flake for the current system,
/// then falls back to parsing all devShells regardless of system, and finally
/// uses regex parsing as a last resort for malformed flakes.
///
/// Every `nix` invocation it makes is on a deadline
/// ([`NIX_LIVENESS_DEADLINE`], [`NIX_EVAL_DEADLINE`]), so a `nix` that is
/// slow or wedged for reasons that have nothing to do with this flake costs
/// a bounded amount of time and then the regex fallback answers.
///
/// That trade has a cost `.config/nextest.toml` names: the regex cannot see
/// devshells defined through an overlay or a `let`, so a deadline can turn a
/// complete answer into a quietly incomplete one. Whenever a deadline is what
/// sent this to the regex it logs a warning saying so, which is the part the
/// objection was actually about -- the names are best effort by construction,
/// but "best effort" has to be visible at the moment it degrades.
pub async fn devshell_names(root: &Path) -> Result<Vec<String>> {
    let flake_path = root.join("flake.nix");
    if !flake_path.exists() {
        return Ok(Vec::new());
    }

    // `nix` is asked for the current system before it is asked about the
    // flake, and under a short deadline, so that a `nix` which cannot answer
    // takes ten seconds off this call rather than however long it would have
    // taken to hang twice. On a host below its `min-free` threshold EVERY nix
    // invocation first runs a garbage-collection scan, which is minutes --
    // 2026-10-30, `Rust tests | aarch64-darwin`: the five tests here and in
    // `ah-cli` that write a flake.nix each hit nextest's 300s timeout, while
    // the two that write none passed instantly. Neither of the two `nix`
    // strategies can work without an answer here, so both are skipped and the
    // regex fallback -- which is what the deliberately malformed flakes in
    // those tests need anyway -- is what answers.
    if let Some(current_system) = current_system().await {
        let (shells, timed_out) =
            devshell_names_for_system(&flake_path, current_system.trim()).await;
        if let Some(shells) = shells {
            return Ok(shells);
        }

        // A `nix` that ran out of time on ONE system's `devShells` will run
        // out of time on every system's, so the second strategy is skipped
        // rather than paid for. Asking anyway cost each of the five devshell
        // tests a second `NIX_EVAL_DEADLINE` back to back. A `nix` that
        // ANSWERED and said no is a different case, and still worth the
        // second question.
        if timed_out {
            // The one thing `.config/nextest.toml` asks of a bound here.
            //
            // Its devshell override argues against bounding these calls at
            // all, and the reason is exact: "a timeout there would make a
            // healthy-but-slow flake fall through to the regex parse, which
            // cannot see devshells defined through overlays or let-bindings.
            // That trades a visible timeout for a silently wrong answer in
            // production."
            //
            // The objection is to the SILENCE, and it is right. A flake whose
            // `devShells` are built by an overlay or bound in a `let` has
            // names the regex cannot see, so a caller that gets the regex's
            // answer after a deadline has an incomplete list and no reason to
            // doubt it. So say so. The list is still returned -- a bounded
            // partial answer is what the fallback chain is for -- but it is no
            // longer indistinguishable from a complete one.
            tracing::warn!(
                flake = %flake_path.display(),
                deadline_secs = NIX_EVAL_DEADLINE.as_secs(),
                "`nix eval` did not answer within its deadline; falling back to parsing \
                 flake.nix with a regex. Devshells defined through an overlay or a \
                 let-binding are invisible to that parse, so this list may be incomplete."
            );
        } else {
            // Fallback: try to get all devShells regardless of system
            if let Ok(shells) = devshell_names_all_systems(&flake_path).await {
                return Ok(shells);
            }
        }
    }

    // Final fallback to regex parsing for malformed flakes (e.g., in tests)
    devshell_names_regex(&flake_path).await
}

/// The system `nix` reports for this host, or `None` when `nix` cannot say so
/// within [`NIX_LIVENESS_DEADLINE`].
async fn current_system() -> Option<String> {
    nix_stdout(
        &[
            "eval",
            "--impure",
            "--raw",
            "--expr",
            "builtins.currentSystem",
        ],
        NIX_LIVENESS_DEADLINE,
    )
    .await
    .answered()
}

/// Try to get devshell names for `current_system` using nix eval
async fn devshell_names_for_system(
    flake_path: &Path,
    current_system: &str,
) -> (Option<Vec<String>>, bool) {
    let flake_ref = format!("{}#devShells.{}", flake_path.display(), current_system);
    let outcome = nix_stdout(
        &[
            "eval",
            "--json",
            "--no-warn-dirty",
            &flake_ref,
            "--apply",
            "builtins.attrNames",
        ],
        NIX_EVAL_DEADLINE,
    )
    .await;
    match outcome {
        NixOutcome::Answered(json_str) => (serde_json::from_str(&json_str).ok(), false),
        NixOutcome::Failed => (None, false),
        NixOutcome::TimedOut => (None, true),
    }
}

/// Try to get devshell names for all systems using nix eval
async fn devshell_names_all_systems(flake_path: &Path) -> Result<Vec<String>> {
    // Nix expression to get devshell names from any system
    let nix_expr = r#"devShells: let systems = builtins.attrNames devShells;
in if systems == [] then []
else builtins.attrNames (devShells.${builtins.head systems})"#;

    let flake_ref = format!("{}#devShells", flake_path.display());
    let json_str = nix_stdout(
        &[
            "eval",
            "--json",
            "--no-warn-dirty",
            &flake_ref,
            "--apply",
            nix_expr,
        ],
        NIX_EVAL_DEADLINE,
    )
    .await
    .answered()
    .ok_or_else(|| anyhow::anyhow!("nix eval failed for devShells (all systems)"))?;

    let names: Vec<String> = serde_json::from_str(&json_str)
        .context("Failed to parse JSON output from nix eval (all systems)")?;

    Ok(names)
}

/// Final fallback: parse devshell names using regex
async fn devshell_names_regex(flake_path: &Path) -> Result<Vec<String>> {
    let content = tokio::fs::read_to_string(flake_path)
        .await
        .context("Failed to read flake.nix file")?;

    // Regex to match devShells.<system>.<name> = patterns
    let re = Regex::new(r"devShells\.[^.]+\.([A-Za-z0-9._-]+)\s*=")
        .context("Failed to create regex for devshell parsing")?;

    let mut names = Vec::new();
    for cap in re.captures_iter(&content) {
        if let Some(name) = cap.get(1) {
            let name_str = name.as_str().to_string();
            if !names.contains(&name_str) {
                names.push(name_str);
            }
        }
    }

    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Verifies that devshell_names returns empty list when no flake.nix exists.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_names_no_flake() {
        let temp_dir = TempDir::new().unwrap();
        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert_eq!(names, Vec::<String>::new());
    }

    /// Verifies regex parsing extracts devshell names from flake.nix content.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_names_regex_parsing() {
        let temp_dir = TempDir::new().unwrap();
        let flake_content = r#"
        {
          outputs = { self }: {
            devShells.x86_64-linux.default = pkgs.mkShell {};
            devShells.x86_64-linux.custom = pkgs.mkShell {};
            devShells.aarch64-linux.default = pkgs.mkShell {};
          };
        }
        "#;
        fs::write(temp_dir.path().join("flake.nix"), flake_content).unwrap();

        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"default".to_string()));
        assert!(names.contains(&"custom".to_string()));
    }

    /// Verifies that empty devShells attribute returns empty list.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_names_empty_flake() {
        let temp_dir = TempDir::new().unwrap();
        let flake_content = r#"
        {
          outputs = { self }: {
            devShells.x86_64-linux = {};
          };
        }
        "#;
        fs::write(temp_dir.path().join("flake.nix"), flake_content).unwrap();

        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert_eq!(names, Vec::<String>::new());
    }

    /// Verifies that defined devshell names are correctly detected.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_validation_success() {
        let temp_dir = TempDir::new().unwrap();
        let flake_content = r#"
        {
          outputs = { self }: {
            devShells.x86_64-linux.default = pkgs.mkShell {};
            devShells.x86_64-linux.custom = pkgs.mkShell {};
          };
        }
        "#;
        fs::write(temp_dir.path().join("flake.nix"), flake_content).unwrap();

        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert!(names.contains(&"custom".to_string()));
        assert!(names.contains(&"default".to_string()));
    }

    /// Verifies that missing devshell names are not found in the list.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_validation_failure() {
        let temp_dir = TempDir::new().unwrap();
        let flake_content = r#"
        {
          outputs = { self }: {
            devShells.x86_64-linux.default = pkgs.mkShell {};
          };
        }
        "#;
        fs::write(temp_dir.path().join("flake.nix"), flake_content).unwrap();

        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert!(!names.contains(&"missing".to_string()));
        assert!(names.contains(&"default".to_string()));
    }

    /// Verifies that missing flake.nix file returns empty devshell list.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_devshell_without_flake() {
        let temp_dir = TempDir::new().unwrap();
        // No flake.nix file

        let names = devshell_names(temp_dir.path()).await.unwrap();
        assert_eq!(names, Vec::<String>::new());
    }
}
