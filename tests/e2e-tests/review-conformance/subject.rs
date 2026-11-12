// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which implementation of `ah review` the suite is pointed at.
//!
//! The suite was built to run twice: against the Rust loop body that shipped
//! until M1 of `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
//! (its baseline — 7 of 7 cases, recorded in the milestone file), and,
//! unchanged, against the ah-lib loop M2 replaced it with. M2 deleted the Rust
//! loop body, so there is one implementation left to point it at, and pointing
//! it at the migrated command changed no case: everything a case does goes
//! through the `ah` binary named here and the environment added here.
//!
//! The seams a case is allowed to depend on are exactly the CLI surface:
//! `ah review changes|codebase|cleanup` and `ah session report`, their flags and
//! exit statuses, the files the run puts under `--output-dir`, and the caller's
//! git repository. A case must not read `parallel-reviewers.json`, a status
//! file, or anything else that is one implementation's bookkeeping.
//!
//! The scripted reviewer agent is reached through `AH_CLAUDE_BINARY`, the
//! production override for the agent binary. That seam sits *below* the loop
//! body — it is how `ah` resolves the agent to launch, whichever loop asks — so
//! it held for both implementations.
//!
//! ## Not a suite that can pass against nothing
//!
//! A conformance run proves something only if the command under test is the
//! implementation it is named for. [`ReviewImplementation::assert_is_the_ah_lib_loop`]
//! establishes that before any case runs: it runs `ah review` in a scratch
//! repository whose ah-lib overlay carries a project review loop that records
//! it was entered and then runs the shipped loop, and requires the record. A
//! binary whose `ah review` never reaches the ah-lib loop — a Rust loop body
//! back in its place, an `ah exec` that cannot find the compiled loop — fails
//! there, by name, instead of reporting a green suite about the wrong thing.

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

/// One implementation of `ah review`, as the suite invokes it.
#[derive(Clone, Debug)]
pub struct ReviewImplementation {
    /// Names the implementation in failure messages and log file names.
    pub name: &'static str,
    /// The `ah` binary every command in a case is run with.
    pub ah_binary: PathBuf,
    /// Added to every command's environment, after the suite's own fencing.
    /// Empty: the ah-lib loop is what `ah review` runs, with nothing to select.
    pub env: Vec<(OsString, OsString)>,
}

impl ReviewImplementation {
    /// The ah-lib loop (`ah-lib/loops/review-fan-out.ts`), which is what
    /// `ah review changes|codebase` dispatches to since M2.
    pub fn ah_lib_loop() -> Self {
        Self {
            name: "ah-lib",
            ah_binary: review_harness::ah_binary_path(),
            env: Vec::new(),
        }
    }

    /// Fail unless `ah review` is dispatched to the ah-lib loop.
    ///
    /// The probe is the override path itself: a project loop in the ah-lib
    /// overlay the probe names (`--ah-lib-overlay`, the scratch repository's
    /// `.ah/ah-lib-overlay`), `loops/review-fan-out.mjs`, writes a
    /// marker naming the argv it was handed, then delegates to the shipped
    /// loop, which a `--dry-run` takes as far as printing its plan without
    /// launching anything. The marker proves the workflow engine ran the
    /// review router, which resolved the project loop; the dry-run plan proves
    /// the shipped loop it delegated to is the one producing `ah review`'s
    /// output.
    pub fn assert_is_the_ah_lib_loop(&self) -> Result<()> {
        let scratch = tempfile::TempDir::new().context("create the probe repository")?;
        let repo = scratch.path().join("repo");
        seed_probe_repository(&repo)?;
        let marker = scratch.path().join("project-loop-entered");
        let overlay_loops = repo.join(".ah/ah-lib-overlay/loops");
        std::fs::create_dir_all(&overlay_loops).context("create the probe overlay")?;
        std::fs::write(
            overlay_loops.join("review-fan-out.mjs"),
            format!(
                "import {{ writeFileSync }} from 'node:fs';\n\
                 export default async function (argv, loop) {{\n\
                 \x20 writeFileSync({marker:?}, JSON.stringify(argv));\n\
                 \x20 return loop.runReviewFanOut(argv);\n\
                 }}\n",
                marker = marker.display().to_string()
            ),
        )
        .context("write the probe's project loop")?;

        let home = scratch.path().join("home");
        std::fs::create_dir_all(&home).context("create the probe's home")?;
        let mut command = Command::new(&self.ah_binary);
        command
            .current_dir(&repo)
            // Named on the command line, so the project loop is the operator's
            // own and runs without `AH_REVIEW_TRUST_PROJECT_LOOP` (a
            // repository's loop that nobody named is refused).
            .arg("--ah-lib-overlay")
            .arg(repo.join(".ah/ah-lib-overlay"))
            .args(["review", "codebase", "--reviewers", "security", "--dry-run"])
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_SESSION_ID")
            .stdin(Stdio::null());
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let output = command.reliable_output().context("run the probe's ah review")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::ensure!(
            output.status.success(),
            "`ah review codebase --dry-run` failed in the probe repository, so the suite cannot \
             establish which implementation it is testing ({}):\n{stdout}\n{stderr}",
            output.status
        );
        let handed = std::fs::read_to_string(&marker).with_context(|| {
            format!(
                "`ah review` never entered the ah-lib loop: the project loop in the probe's \
                 ah-lib overlay did not run, so this binary's review is not the ah-lib loop \
                 the suite is named for.\n{stdout}\n{stderr}"
            )
        })?;
        anyhow::ensure!(
            handed.contains("codebase") && handed.contains("--dry-run"),
            "the project loop was handed {handed}, not the invocation"
        );
        anyhow::ensure!(
            stdout.contains("--- Dry Run ---") && stdout.contains("security:"),
            "the shipped loop the probe delegated to did not produce the review's plan:\n{stdout}"
        );
        Ok(())
    }
}

/// A one-commit repository with a tracked source file, for the probe.
fn seed_probe_repository(repo: &Path) -> Result<()> {
    std::fs::create_dir_all(repo.join("src"))?;
    let git = |args: &[&str]| -> Result<()> {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("run git {args:?}"))?;
        anyhow::ensure!(
            status.success(),
            "git {args:?} failed in the probe repository"
        );
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "review-conformance@test.invalid"])?;
    git(&["config", "user.name", "Review Conformance"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    std::fs::write(repo.join(".gitignore"), "target/\n")?;
    std::fs::write(repo.join("src/lib.rs"), "// probe\n")?;
    git(&["add", "."])?;
    git(&["commit", "-q", "-m", "probe"])?;
    Ok(())
}
