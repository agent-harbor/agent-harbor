// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The target's revocation-list fetcher (`specs/Sandboxing/Key-Broker.md`
//! § "Blocking a computer").
//!
//! ```text
//! ah-key-revocation-fetch --config <file>          one round (a timer runs it every minute)
//! ah-key-revocation-fetch --config <file> --init   write a missing RevokedKeys file (last good lists, or empty),
//!                                                  and keep only trusted CAs in the CA file
//! ```
//!
//! One line per authority goes to standard error (the journal). It fails
//! when the configuration is wrong, when the revocation file could not be
//! built, when the CA file `sshd` reads could not be written, when some
//! authority has no last good list yet (it names each one: `sshd` accepts
//! no certificate of its CA), or when a connection a list names could not
//! be confirmed as closed. A refused or unreachable list leaves the last
//! good one.

// Its one output is the journal: a line per authority on standard error.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::process::ExitCode;

use ah_key_revocation::connections::{self, SshdJournal};
use ah_key_revocation::target::{FileOutcome, Outcome, Target, TargetConfig, UrlSource};

const USAGE: &str = "usage: ah-key-revocation-fetch --config <file> [--init]";

/// End the open connections the last good lists name. One that cannot be
/// confirmed as the named login's stays open, and is reported
/// ([`Target::disconnect_warning`]) until a round has none. Whether any was.
fn end_named_connections(target: &Target, now: u64) -> bool {
    let (disconnects, errors) = target.disconnects();
    let config = target.config();
    let journal = SshdJournal::new(
        config.journalctl.as_deref(),
        config.systemctl.as_deref(),
        &config.sshd_programs,
    );
    let mut report = connections::end_named(&journal, &disconnects);
    report.unconfirmed.extend(
        errors
            .into_iter()
            .map(|error| format!("the connections a list names could not all be read: {error}")),
    );
    for sentence in &report.ended {
        eprintln!("ah-key-revocation-fetch: {sentence}");
    }
    for sentence in &report.unconfirmed {
        eprintln!("ah-key-revocation-fetch: not confirmed as closed: {sentence}");
    }
    for sentence in &report.left {
        eprintln!("ah-key-revocation-fetch: stays: {sentence}");
    }
    // Reported only: the round's outcome is not changed by them.
    for sentence in &report.untold {
        eprintln!("ah-key-revocation-fetch: cannot tell: {sentence}");
    }
    if let Some(error) = &report.forged_unread {
        eprintln!("ah-key-revocation-fetch: forged login lines could not be counted: {error}");
    }
    if report.forged > 0 {
        // No connection of sshd's: the round, its record and health are
        // left alone.
        eprintln!(
            "ah-key-revocation-fetch: {} forged login line(s) ignored: written by an account \
             other than root's, they name a certificate to disconnect",
            report.forged
        );
    }
    if let Err(error) = target.record_disconnect_round(&report.unconfirmed) {
        eprintln!("ah-key-revocation-fetch: cannot record the round: {error}");
    }
    if let Err(error) = target.record_untold_round(&report.untold) {
        eprintln!("ah-key-revocation-fetch: cannot record the round: {error}");
    }
    if let Some(warning) = target.disconnect_warning(now) {
        eprintln!("ah-key-revocation-fetch: warning: {warning}");
    }
    if let Some(info) = target.untold_info(now) {
        eprintln!("ah-key-revocation-fetch: info: {info}");
    }
    !report.unconfirmed.is_empty()
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ah-key-revocation-fetch: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Vec<String>) -> Result<ExitCode, String> {
    let mut config = None;
    let mut init = false;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--config" => {
                config = Some(PathBuf::from(
                    args.next().ok_or_else(|| format!("--config needs a file\n{USAGE}"))?,
                ));
            }
            "--init" => init = true,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    let config = config.ok_or_else(|| format!("--config is required\n{USAGE}"))?;
    let target = Target::new(TargetConfig::load(&config)?)?;
    if init {
        // First, whatever happens to the revocation file: only CAs whose
        // lists are kept stay trusted, and the file is empty when there is
        // none.
        for problem in target.prune_trusted_cas()? {
            eprintln!("ah-key-revocation-fetch: warning: {problem}");
        }
        let path = target.config().revoked_keys.display().to_string();
        if target.init()? {
            let without = target.authorities_without_a_last_good_list()?;
            if without.len() == target.config().authorities.len() {
                eprintln!("ah-key-revocation-fetch: wrote an empty {path}");
            } else {
                eprintln!("ah-key-revocation-fetch: wrote {path} from the last good lists");
            }
        } else {
            eprintln!("ah-key-revocation-fetch: {path} is there; it is not replaced");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let report = target.refresh(&UrlSource::default());
    for (name, outcome) in &report.authorities {
        match outcome {
            Outcome::Updated { version } => {
                eprintln!("ah-key-revocation-fetch: {name}: version {version} accepted");
            }
            Outcome::Unchanged { version } => {
                eprintln!("ah-key-revocation-fetch: {name}: version {version}, unchanged");
            }
            Outcome::Refused { reason } => {
                eprintln!(
                    "ah-key-revocation-fetch: {name}: refused, the last good list stays: {reason}"
                );
            }
            Outcome::Unreachable { reason } => {
                eprintln!(
                    "ah-key-revocation-fetch: {name}: no answer, the last good list stays: {reason}"
                );
            }
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    for authority in target.health(now) {
        for warning in authority.warnings {
            eprintln!("ah-key-revocation-fetch: warning: {warning}");
        }
    }
    if let Some(warning) = target.file_health() {
        eprintln!("ah-key-revocation-fetch: warning: {warning}");
    }
    // Connections a list names end at every round, so a login that slipped
    // in before the new file was in place ends at the next one.
    let ending_failed = end_named_connections(&target, now);
    let file_failed = match report.revoked_keys {
        FileOutcome::Rewritten => {
            eprintln!(
                "ah-key-revocation-fetch: {} rewritten",
                target.config().revoked_keys.display()
            );
            false
        }
        FileOutcome::PutBack(why) => {
            eprintln!(
                "ah-key-revocation-fetch: {} put back from the last good lists: {why}",
                target.config().revoked_keys.display()
            );
            false
        }
        FileOutcome::Kept => false,
        FileOutcome::Failed(error) => {
            eprintln!(
                "ah-key-revocation-fetch: {} kept as it was: {error}",
                target.config().revoked_keys.display()
            );
            true
        }
    };
    let ca_failed = match &report.ca_file {
        Ok(()) => false,
        Err(error) => {
            eprintln!(
                "ah-key-revocation-fetch: the CA file {}: {error}",
                target.trusted_ca_file().display()
            );
            true
        }
    };
    // Until each authority has a last good list, sshd accepts no
    // certificate of its CA, and the round says so by failing.
    let lists_missing = match target.authorities_without_a_last_good_list() {
        Ok(names) if names.is_empty() => false,
        Ok(names) => {
            eprintln!(
                "ah-key-revocation-fetch: no list of {} has been accepted yet: sshd accepts no \
                 certificate of {}",
                names.join(", "),
                if names.len() == 1 {
                    "its CA"
                } else {
                    "their CAs"
                }
            );
            true
        }
        Err(error) => {
            eprintln!("ah-key-revocation-fetch: {error}");
            true
        }
    };
    Ok(
        if file_failed || ending_failed || ca_failed || lists_missing {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        },
    )
}
