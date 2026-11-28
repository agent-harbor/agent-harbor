// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent silence-verdict`: how an investigating agent session ends.
//!
//! A silence incident with `on_silence = "investigate"` starts an agent
//! session whose task is to find out why the stalled session stopped
//! (`specs/Halt-Discovery.md` § "Investigation of silent sessions"). It ends
//! with **one verdict**, and this is the command that writes it.
//!
//! # Why a command and a file rather than a channel
//!
//! The investigator runs sandboxed and must not hold any channel into the
//! stalled session — that is the whole of its read-only boundary. So the
//! verdict lands as a file in the investigation's own scratch directory
//! (its working directory), and the recorder, which is unsandboxed and owns
//! the stalled session's AHR, reads it there. A verdict written after the
//! time budget expired is still readable, which a socket's would not be.
//!
//! # Why the vocabulary is checked here as well as there
//!
//! The recorder validates everything again before it records anything: this
//! command is convenience, not a trust boundary, and an investigation that
//! writes the file by hand is checked exactly the same way. Checking here
//! too is what turns "the verdict was rejected, and the incident is
//! inconclusive" into a message the agent can still act on while it has
//! budget left.

// This is a CLI command: its one line of output is its answer to the agent
// that ran it (`specs/Logging-Guidelines.md`).
#![allow(clippy::disallowed_methods)]

use anyhow::{Result, bail};
use clap::Args;

use ah_tui::silence_investigation::{VERDICT_FILE_NAME, VerdictReport};

/// Record this investigation's verdict on a silent session.
#[derive(Args, Debug, Clone)]
pub struct SilenceVerdictArgs {
    /// The verdict: `known`, `novel`, `not_a_stall` or `inconclusive`.
    #[arg(long, value_name = "VERDICT")]
    pub verdict: String,

    /// For `known`: the catalogued mechanism that explains the silence, as
    /// `specs/Halt-Mechanisms.md` spells its id (for example
    /// `prompt.password`). Nothing outside that file is accepted.
    #[arg(long, value_name = "ID")]
    pub mechanism: Option<String>,

    /// For `inconclusive`: what evidence was missing. Repeatable, and each
    /// value is one of `ahr`, `screen`, `llm_traffic`, `hang_diagnosis`,
    /// `process_tree`, `incident`, `catalogue`, `issues`, `other`.
    #[arg(long = "missing", value_name = "WHAT")]
    pub missing: Vec<String>,

    /// The issue this investigation filed, or appended an occurrence to, as
    /// its bare `YYYY-MM-DD-<slug>.org` file name.
    #[arg(long, value_name = "FILE")]
    pub issue: Option<String>,

    /// Where to write the verdict. The default is `verdict.json` in the
    /// working directory, which is the scratch directory the investigation
    /// was launched in — so the ordinary invocation names no path at all.
    #[arg(long, value_name = "PATH")]
    pub out: Option<std::path::PathBuf>,
}

impl SilenceVerdictArgs {
    /// Validate the verdict and write it.
    ///
    /// # Errors
    ///
    /// When a field is outside its closed vocabulary, or the file cannot be
    /// written.
    pub fn run(&self) -> Result<()> {
        let report = VerdictReport {
            verdict: self.verdict.trim().to_string(),
            mechanism: self.mechanism.clone(),
            missing_evidence: self.missing.clone(),
            issue: self.issue.clone(),
            // The investigation's own id, as the substrate set it in this
            // process's environment — never something the agent typed.
            session: std::env::var("AH_SESSION_ID").ok().filter(|id| !id.trim().is_empty()),
        };
        if let Err(error) = report.validate() {
            bail!("{error}");
        }
        let path = match &self.out {
            Some(path) => path.clone(),
            None => std::env::current_dir()?.join(VERDICT_FILE_NAME),
        };
        let json = serde_json::to_string_pretty(&report)?;
        std::fs::write(&path, format!("{json}\n"))?;
        println!("Recorded the verdict in {}", path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(verdict: &str) -> SilenceVerdictArgs {
        SilenceVerdictArgs {
            verdict: verdict.to_string(),
            mechanism: None,
            missing: Vec::new(),
            issue: None,
            out: None,
        }
    }

    /// A catalogued verdict is written in the shape the recorder reads.
    #[test]
    #[serial_test::parallel(env)]
    fn a_catalogued_verdict_round_trips_to_the_recorder_s_reader() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let out = scratch.path().join(VERDICT_FILE_NAME);
        SilenceVerdictArgs {
            mechanism: Some("behaviour.command_loop".to_string()),
            out: Some(out.clone()),
            ..args("known")
        }
        .run()
        .expect("a catalogued mechanism is accepted");

        let read = ah_tui::silence_investigation::read_verdict(scratch.path())
            .expect("the recorder reads what this command wrote");
        assert_eq!(read.verdict, "known");
        assert_eq!(read.mechanism, "behaviour.command_loop");
        assert!(
            read.detector.contains("Agent Loop Detector"),
            "the detector comes from the catalogue: {}",
            read.detector
        );
    }

    /// The command refuses what the recorder would refuse, while the agent
    /// still has budget to correct it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_verdict_outside_the_vocabulary_is_refused_here_too() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let out = scratch.path().join(VERDICT_FILE_NAME);

        let error = SilenceVerdictArgs {
            out: Some(out.clone()),
            ..args("probably_fine")
        }
        .run()
        .expect_err("not a verdict");
        assert!(error.to_string().contains("is not one of"));

        let error = SilenceVerdictArgs {
            mechanism: Some("prompt.invented".to_string()),
            out: Some(out.clone()),
            ..args("known")
        }
        .run()
        .expect_err("not catalogued");
        assert!(error.to_string().contains("specs/Halt-Mechanisms.md"));

        let error = SilenceVerdictArgs {
            missing: vec!["everything".to_string()],
            out: Some(out.clone()),
            ..args("inconclusive")
        }
        .run()
        .expect_err("not a missing-evidence value");
        assert!(error.to_string().contains("is not one of"));

        assert!(
            !out.exists(),
            "a refused verdict writes nothing: a half-written file would be read as the answer"
        );
    }
}
