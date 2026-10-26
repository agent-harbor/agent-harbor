// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The manual forwarding fallback (`specs/Email-Login-Link-Forwarding.md`
//! § 6, "Manual forwarding with a copyable address and sender filter";
//! Credential-Automation M23 part T2C):
//!
//! * [`manual_recipe_for`] — the recipe `setup --mode manual` prints after
//!   the address: the provider's settings page, steps and filter text, from
//!   the provider modules' label tables
//!   ([`ah_credentials::forwarding_setup::manual_recipe`]);
//! * [`Osc52`] — `--copy`: the address on the clipboard through the
//!   terminal's OSC 52 sequence, only when stdout is a terminal, cleared
//!   after [`CLIPBOARD_CLEAR_AFTER`] if it is unchanged (operator decision 7:
//!   OSC 52 only, never the platform clipboard);
//! * [`run_verify`] — `ah credentials email-forwarding verify`: parts (b) and
//!   (c) of the Tier-2 gate for a rule the operator made, after the operator
//!   confirms the expected rule (part (a) without a read-back: no window is
//!   open), then activation of a `pending-verification` mailbox.
//!
//! The address is never logged: the OSC 52 sequence goes to stdout only,
//! and no log line or error carries it.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::io::Write;
use std::time::Duration;

use ah_credentials::forwarding_setup::agent::AgentSetupError;
use ah_credentials::forwarding_setup::gate::{
    ProbeConfig, ProbeTarget, run_negative_probe, run_positive_probe,
};
use ah_credentials::forwarding_setup::{
    ManualRecipe, OperatorPrompter, OperatorQuestion, SetupCancel, manual_recipe,
};
use ah_credentials::{ChannelState, LoginMailChannel, VerificationRecord};
use anyhow::{Result, anyhow};
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::email_forwarding::{LoginMailboxClient, RestLoginMailChannel};
use super::email_forwarding_playbook::{ProviderArg, resolve_sender_profiles};

/// How long `--copy` leaves the address on the clipboard.
pub const CLIPBOARD_CLEAR_AFTER: Duration = Duration::from_secs(60);

/// The recipe of `--provider` (default `other`) for the requested sender
/// profiles (default `claude`). An unknown or forwarding-confirmation
/// profile is refused, before anything is created.
pub fn manual_recipe_for(
    provider: Option<ProviderArg>,
    sender_profiles: &[String],
) -> Result<ManualRecipe> {
    let (_, domains) = resolve_sender_profiles(sender_profiles)?;
    Ok(manual_recipe(
        provider.and_then(ProviderArg::provider),
        &domains,
    ))
}

// ---------------------------------------------------------------------------
// OSC 52
// ---------------------------------------------------------------------------

/// The OSC 52 sequences (xterm's "Manipulate Selection Data",
/// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Operating-System-Commands>)
/// on the clipboard selection `c`.
pub struct Osc52;

impl Osc52 {
    /// Put `text` on the clipboard.
    pub fn set(text: &str) -> String {
        format!(
            "\x1b]52;c;{}\x07",
            base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
        )
    }

    /// Clear the clipboard: a parameter that is neither base64 nor `?`
    /// clears the selection.
    pub fn clear() -> &'static str {
        "\x1b]52;c;!\x07"
    }

    /// Ask the terminal for the clipboard (most terminals refuse to answer).
    pub fn query() -> &'static str {
        "\x1b]52;c;?\x07"
    }

    /// The text of a terminal's answer to [`Self::query`]
    /// (`ESC ] 52 ; c ; <base64> BEL|ST`), or `None` when it is not one.
    pub fn parse_reply(reply: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(reply).ok()?;
        let start = text.find("\x1b]52;")? + 5;
        let rest = &text[start..];
        let (_, data) = rest.split_once(';')?;
        let data = data.trim_end_matches('\x07').trim_end_matches("\x1b\\");
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
        String::from_utf8(bytes).ok()
    }
}

/// Where `--copy` writes: the process's stdout in production
/// ([`StdoutClipboard`]); a recording terminal in tests.
pub trait ClipboardTerminal {
    /// Whether the output is a terminal (OSC 52 is written only then).
    fn is_terminal(&self) -> bool;
    /// Write one control sequence.
    fn write_sequence(&mut self, sequence: &str) -> std::io::Result<()>;
    /// The clipboard as the terminal reports it (OSC 52 query), or `None`
    /// when it does not answer.
    fn read_clipboard(&mut self) -> Option<String>;
}

/// What `--copy` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOutcome {
    /// The sequence was written.
    Copied,
    /// stdout is not a terminal: nothing was written.
    NotATerminal,
}

/// What clearing did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearOutcome {
    /// The clipboard still held the address and was cleared.
    Cleared,
    /// The terminal reported other contents: they are kept.
    Changed,
    /// The terminal does not report the clipboard; it was cleared, since
    /// the address may still be there.
    ClearedUnread,
}

/// Put `address` on the clipboard of `terminal` (only a terminal).
pub fn copy_address(terminal: &mut dyn ClipboardTerminal, address: &str) -> CopyOutcome {
    if !terminal.is_terminal() {
        return CopyOutcome::NotATerminal;
    }
    match terminal.write_sequence(&Osc52::set(address)) {
        Ok(()) => CopyOutcome::Copied,
        Err(_) => CopyOutcome::NotATerminal,
    }
}

/// Clear the clipboard of `terminal` if it still holds `address`
/// ([`ClearOutcome`]).
pub fn clear_if_unchanged(terminal: &mut dyn ClipboardTerminal, address: &str) -> ClearOutcome {
    match terminal.read_clipboard() {
        Some(current) if current != address => ClearOutcome::Changed,
        read => {
            let _ = terminal.write_sequence(Osc52::clear());
            if read.is_some() {
                ClearOutcome::Cleared
            } else {
                ClearOutcome::ClearedUnread
            }
        }
    }
}

/// The process's stdout (module documentation); the clipboard is read back
/// through the controlling terminal (`/dev/tty`, Unix only).
#[derive(Debug, Default)]
pub struct StdoutClipboard;

impl ClipboardTerminal for StdoutClipboard {
    fn is_terminal(&self) -> bool {
        use std::io::IsTerminal;
        std::io::stdout().is_terminal()
    }

    fn write_sequence(&mut self, sequence: &str) -> std::io::Result<()> {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(sequence.as_bytes())?;
        stdout.flush()
    }

    fn read_clipboard(&mut self) -> Option<String> {
        #[cfg(unix)]
        {
            query_tty_clipboard(Duration::from_millis(500))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// Send the OSC 52 query to the controlling terminal and read its answer
/// within `wait`, with the terminal in raw mode for the read (restored
/// before returning).
#[cfg(unix)]
fn query_tty_clipboard(wait: Duration) -> Option<String> {
    use std::io::Read;

    use nix::sys::termios::{SetArg, SpecialCharacterIndices, cfmakeraw, tcgetattr, tcsetattr};

    let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").ok()?;
    let original = tcgetattr(&tty).ok()?;
    let mut raw = original.clone();
    cfmakeraw(&mut raw);
    // A read returns after 0.1 s without input, so the loop sees the
    // deadline.
    raw.control_chars[SpecialCharacterIndices::VMIN as usize] = 0;
    raw.control_chars[SpecialCharacterIndices::VTIME as usize] = 1;
    tcsetattr(&tty, SetArg::TCSANOW, &raw).ok()?;
    let mut reply = Vec::new();
    if tty.write_all(Osc52::query().as_bytes()).and_then(|()| tty.flush()).is_ok() {
        let deadline = std::time::Instant::now() + wait;
        let mut buffer = [0u8; 256];
        while std::time::Instant::now() < deadline && reply.len() < 64 * 1024 {
            match tty.read(&mut buffer) {
                Ok(0) => {}
                Ok(n) => reply.extend_from_slice(&buffer[..n]),
                Err(_) => break,
            }
            if reply.ends_with(b"\x07") || reply.ends_with(b"\x1b\\") {
                break;
            }
        }
    }
    let _ = tcsetattr(&tty, SetArg::TCSANOW, &original);
    let text = Osc52::parse_reply(&reply);
    zeroize::Zeroize::zeroize(&mut reply);
    text
}

// ---------------------------------------------------------------------------
// verify
// ---------------------------------------------------------------------------

/// A validated `verify` request.
#[derive(Debug, Clone)]
pub struct VerifyPlan {
    /// The login sender profiles the rule forwards.
    pub sender_profiles: Vec<String>,
    /// Their sender domains.
    pub sender_domains: Vec<String>,
    /// `--account-email`: the negative check mail's recipient.
    pub account_email: Option<String>,
    /// The probes' timings.
    pub probes: ProbeConfig,
}

/// The bounds of `--probe-timeout-seconds` (the server caps a pending
/// login's window at 900 seconds), as `setup --mode agent-interactive`.
const PROBE_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 60..=900;
/// The bounds of `--negative-window-seconds`.
const NEGATIVE_WINDOW_RANGE: std::ops::RangeInclusive<u64> = 30..=1800;

/// Validate the `verify` options. Nothing is opened here.
pub fn plan_verify(
    sender_profiles: &[String],
    account_email: Option<String>,
    probe_timeout_seconds: Option<u64>,
    negative_window_seconds: Option<u64>,
) -> Result<VerifyPlan> {
    let (sender_profiles, sender_domains) = resolve_sender_profiles(sender_profiles)?;
    let probe = probe_timeout_seconds.unwrap_or(600);
    if !PROBE_TIMEOUT_RANGE.contains(&probe) {
        return Err(anyhow!(
            "--probe-timeout-seconds must be between 60 and 900"
        ));
    }
    let negative = negative_window_seconds.unwrap_or(300);
    if !NEGATIVE_WINDOW_RANGE.contains(&negative) {
        return Err(anyhow!(
            "--negative-window-seconds must be between 30 and 1800"
        ));
    }
    Ok(VerifyPlan {
        sender_profiles,
        sender_domains,
        account_email,
        probes: ProbeConfig {
            probe_timeout: Duration::from_secs(probe),
            negative_window: Duration::from_secs(negative),
            ..ProbeConfig::default()
        },
    })
}

/// The rule the operator confirms (gate part (a) without a read-back): the
/// question names the sender domains it must be scoped to.
pub fn expected_rule_question(sender_domains: &[String]) -> String {
    let domains = sender_domains.join(", ");
    format!(
        "Agent Harbor cannot read the rule you created; it checks delivery instead. The rule \
         must have exactly one kind of condition, the sender ({domains}), and forward or \
         redirect to the Agent Harbor login address; forwarding of all mail must be off.\n\
         Does your rule forward only mail from {domains} to the Agent Harbor login address, \
         with forwarding of all mail off?"
    )
}

/// The verification record's rule digest: a SHA-256 of the confirmed
/// expected rule (there is no harness-read text).
fn rule_digest(question: &str) -> String {
    hex::encode(Sha256::digest(question.as_bytes()))
}

/// What a `verify` run produced: the JSON document and, on failure, the
/// error the command exits with.
#[derive(Debug)]
pub struct VerifyOutcome {
    /// `{"action": "verified" | "verify-failed", "account", "gate", …}`.
    pub value: Value,
    /// The failure, when the run failed.
    pub error: Option<anyhow::Error>,
}

fn probe_value(outcome: &str, reason: Option<&str>) -> Value {
    json!({ "outcome": outcome, "reason": reason })
}

/// `verify` (module documentation) on `account`'s login mailbox on
/// `client`'s server, with `operator` answering at the terminal. A failed
/// confirmation or probe leaves the mailbox as it was (a
/// `pending-verification` mailbox stays pending); an `active` mailbox (one
/// set up by `--mode manual` or `--mode playbook`, which stay active, open
/// decision 4) is re-verified without an activation.
pub async fn run_verify(
    plan: &VerifyPlan,
    client: &LoginMailboxClient,
    account: &str,
    operator: &dyn OperatorPrompter,
    cancel: &SetupCancel,
) -> Result<VerifyOutcome> {
    let view = client.get(account).await.map_err(|error| {
        anyhow::Error::new(error)
            .context(format!("read the login mailbox on {}", client.base_url()))
    })?;
    let started_at = chrono::Utc::now();
    let pending = view.channel_state == ChannelState::PendingVerification.as_str();
    let mut gate = json!({
        "readBack": null,
        "operatorConfirmed": false,
        "positiveProbe": null,
        "negativeProbe": null,
        "channelState": view.channel_state,
        "activation": "not-run",
    });
    let failed = |gate: Value, error: AgentSetupError| VerifyOutcome {
        value: json!({
            "action": "verify-failed",
            "account": account,
            "error": error.code(),
            "gate": gate,
        }),
        error: Some(anyhow!(
            "{error} ({}); the login mailbox of '{account}' is unchanged ({}). Fix the rule and \
             run `ah credentials email-forwarding verify {account}` again, or revoke it with \
             `ah credentials email-forwarding revoke {account}`.",
            error.code(),
            view.channel_state
        )),
    };

    let question = expected_rule_question(&plan.sender_domains);
    if !operator
        .confirm(&OperatorQuestion::RuleSummary {
            text: question.clone(),
        })
        .await
    {
        return Ok(failed(gate, AgentSetupError::OperatorRejectedRule));
    }
    gate["operatorConfirmed"] = json!(true);

    let channel = RestLoginMailChannel::new(client.clone(), account);
    let target = ProbeTarget {
        login_profile: &plan.sender_profiles[0],
        sender_domains: &plan.sender_domains,
        expected_domains: plan.sender_domains.clone(),
        account_email: plan.account_email.as_deref(),
        site: "your mail provider",
    };
    let positive = match run_positive_probe(&channel, operator, cancel, &plan.probes, &target).await
    {
        Ok(record) => {
            gate["positiveProbe"] = probe_value("passed", None);
            record
        }
        Err(error) => {
            let error = AgentSetupError::from(error);
            if let AgentSetupError::DeliveryProbeFailed(reason) = &error {
                gate["positiveProbe"] = probe_value(error.code(), Some(reason.code()));
            }
            return Ok(failed(gate, error));
        }
    };
    let negative =
        match run_negative_probe(&channel, operator, None, cancel, &plan.probes, &target).await {
            Ok(record) => {
                gate["negativeProbe"] = probe_value("passed", None);
                record
            }
            Err(error) => {
                let error = AgentSetupError::from(error);
                if error.is_gate_failure() {
                    let reason = match &error {
                        AgentSetupError::NegativeProbeArrived(domain) => Some(domain.as_str()),
                        _ => None,
                    };
                    gate["negativeProbe"] = probe_value(error.code(), reason);
                }
                return Ok(failed(gate, error));
            }
        };
    if !pending {
        // Open decision 4: an active mailbox stays active; the probes
        // re-verified its rule.
        gate["activation"] = json!("already-active");
        return Ok(VerifyOutcome {
            value: json!({ "action": "verified", "account": account, "gate": gate }),
            error: None,
        });
    }
    let record = VerificationRecord {
        mode: "verify".to_string(),
        sender_profiles: plan.sender_profiles.clone(),
        confirmation_sender_domain: None,
        rule_digest: rule_digest(&question),
        operator_confirmed: true,
        positive_probe: positive,
        negative_probe: negative,
        started_at,
        completed_at: chrono::Utc::now(),
    };
    match channel.activate(&record).await {
        Ok(ChannelState::Active) => {
            gate["channelState"] = json!(ChannelState::Active.as_str());
            gate["activation"] = json!("activated");
            Ok(VerifyOutcome {
                value: json!({ "action": "verified", "account": account, "gate": gate }),
                error: None,
            })
        }
        Ok(ChannelState::PendingVerification) => Ok(failed(
            gate,
            AgentSetupError::ActivationRefused(ah_credentials::LoginMailChannelError::Rejected(
                "the server did not activate the mailbox".into(),
            )),
        )),
        Err(error) => Ok(failed(gate, AgentSetupError::ActivationRefused(error))),
    }
}

/// What `verify` prints on stdout: with `json` the document, otherwise one
/// line for a run that passed (a failure is reported by the exit error).
pub fn write_verify_result(
    out: &mut dyn Write,
    outcome: &VerifyOutcome,
    account: &str,
    json: bool,
) -> std::io::Result<()> {
    if json {
        let document =
            serde_json::to_string_pretty(&outcome.value).map_err(std::io::Error::other)?;
        return writeln!(out, "{document}");
    }
    if outcome.error.is_some() {
        return Ok(());
    }
    match outcome.value["gate"]["activation"].as_str() {
        Some("activated") => writeln!(
            out,
            "The forwarding rule passed the delivery checks; the login mailbox of account \
             '{account}' is active."
        ),
        _ => writeln!(
            out,
            "The forwarding rule passed the delivery checks; the login mailbox of account \
             '{account}' was already active."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal that records what it was sent.
    struct Recording {
        terminal: bool,
        written: Vec<String>,
        clipboard: Option<String>,
    }

    impl ClipboardTerminal for Recording {
        fn is_terminal(&self) -> bool {
            self.terminal
        }
        fn write_sequence(&mut self, sequence: &str) -> std::io::Result<()> {
            self.written.push(sequence.to_string());
            Ok(())
        }
        fn read_clipboard(&mut self) -> Option<String> {
            self.clipboard.clone()
        }
    }

    const ADDRESS: &str = "alice.login-0f3a9c2e7b@mail.example.test";

    /// `--copy` writes OSC 52 to a terminal only, and clears the clipboard
    /// after the wait only when it still holds the address (or cannot be
    /// read).
    #[test]
    #[serial_test::parallel(env)]
    fn osc52_copy_goes_to_a_terminal_only_and_clears_when_unchanged() {
        let sequence = Osc52::set(ADDRESS);
        assert!(sequence.starts_with("\x1b]52;c;") && sequence.ends_with('\x07'));
        assert!(!sequence.contains(ADDRESS), "the address is base64-encoded");
        assert_eq!(
            Osc52::parse_reply(sequence.as_bytes()).as_deref(),
            Some(ADDRESS)
        );
        assert_eq!(
            Osc52::parse_reply(format!("{}\x1b\\", sequence.trim_end_matches('\x07')).as_bytes())
                .as_deref(),
            Some(ADDRESS)
        );
        assert_eq!(Osc52::parse_reply(b"garbage"), None);

        let mut piped = Recording {
            terminal: false,
            written: Vec::new(),
            clipboard: None,
        };
        assert_eq!(copy_address(&mut piped, ADDRESS), CopyOutcome::NotATerminal);
        assert!(piped.written.is_empty());

        let mut tty = Recording {
            terminal: true,
            written: Vec::new(),
            clipboard: Some(ADDRESS.to_string()),
        };
        assert_eq!(copy_address(&mut tty, ADDRESS), CopyOutcome::Copied);
        assert_eq!(clear_if_unchanged(&mut tty, ADDRESS), ClearOutcome::Cleared);
        assert_eq!(
            tty.written,
            vec![Osc52::set(ADDRESS), Osc52::clear().to_string()]
        );

        tty.clipboard = Some("something the operator copied".to_string());
        tty.written.clear();
        assert_eq!(clear_if_unchanged(&mut tty, ADDRESS), ClearOutcome::Changed);
        assert!(tty.written.is_empty(), "other contents are kept");

        tty.clipboard = None;
        assert_eq!(
            clear_if_unchanged(&mut tty, ADDRESS),
            ClearOutcome::ClearedUnread
        );
        assert_eq!(tty.written, vec![Osc52::clear().to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn verify_options_are_validated() {
        let plan = plan_verify(&[], None, None, None).expect("defaults");
        assert_eq!(plan.sender_domains, ["mail.anthropic.com"]);
        assert_eq!(plan.probes.probe_timeout, Duration::from_secs(600));
        assert!(plan_verify(&[], None, Some(30), None).is_err());
        assert!(plan_verify(&[], None, None, Some(5)).is_err());
        assert!(plan_verify(&["google-forwarding-confirmation".into()], None, None, None).is_err());
        let question = expected_rule_question(&plan.sender_domains);
        assert!(question.contains("mail.anthropic.com"));
        assert_eq!(rule_digest(&question).len(), 64);
    }
}
