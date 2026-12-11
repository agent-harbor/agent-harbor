// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The department shield's detectors and session at the boundaries their
//! documentation states.
//!
//! The detectors are pure functions from text to byte spans
//! (`src/shield/detectors.rs`). A missed value is financial or personal data
//! in a provider log, so they lean toward recall where a checksum or a format
//! keeps false positives rare, and every one must return spans, not panic,
//! for any text: a streamed chunk can end anywhere. The module's unit tests
//! cover the main shapes; these cases cover the edges a mutation pass found
//! unpinned:
//!
//! * a number after punctuation that follows a letter is a whole number, not
//!   the tail of a longer one (`ABA/021000021`, `Tel.415-555-0132`);
//! * fewer than five characters are never an IBAN, whatever their MOD 97-10
//!   remainder;
//! * a bare taxpayer id after a CJK label is found even when its 40-byte
//!   context window starts inside a multi-byte character;
//! * a formatted SSN needs all nine digits, and an `@` with no domain after
//!   it is not an email, even at the very end of the text;
//! * an international phone number ends before a run of separators;
//! * a conformed signature (`/s/`) after other text names the signer, and a
//!   signature-block cue counts up to six lines away on either side.
//! * a session reports exactly the patterns it was built with, which are the
//!   ones it applies.

use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_active_proxy::shield::{ShieldPattern, ShieldSession, TokenKey, detectors};

// ------------------------------------------------------------------ logging

type TestResult = Result<(), Box<dyn Error>>;

/// Every test here finishes in milliseconds; the bound only turns a scan
/// that stopped advancing into a failure with a log instead of a hang.
const DEADLINE: Duration = Duration::from_secs(60);

/// Run `test` with a unique, create-only log under
/// `target/test-logs/ah-active-proxy/` (AGENTS.md "Test writing guidelines":
/// terse on success; on failure the panic names the log and its size).
fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult + Send + 'static) {
    let (log, path) = unique_log(test_name).expect("create unique test log");
    let mut worker_log = log.try_clone().expect("share the test log");
    let (done, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| test(&mut worker_log)));
        let _ = done.send(match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(payload) => Err(payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "test panicked".to_owned())),
        });
    });
    let message = match outcome.recv_timeout(DEADLINE) {
        Ok(Ok(())) => return,
        Ok(Err(message)) => message,
        Err(_) => format!("did not finish within {DEADLINE:?}"),
    };
    fail_with_log(log, &path, &message);
}

fn unique_log(test_name: &str) -> std::io::Result<(File, PathBuf)> {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-active-proxy");
    std::fs::create_dir_all(&directory)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{test_name}-{}-{stamp}.log", std::process::id()));
    let log = File::options().write(true).create_new(true).open(&path)?;
    Ok((log, path))
}

fn fail_with_log(mut log: File, path: &std::path::Path, message: &str) -> ! {
    let _ = writeln!(log, "FAILED: {message}");
    let _ = log.flush();
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    panic!("{message}\nfull log: {} ({size} bytes)", path.display());
}

// ------------------------------------------------------------------ helpers

/// The texts of `spans` in `text`, for readable assertions.
fn texts<'a>(text: &'a str, spans: &[Range<usize>]) -> Vec<&'a str> {
    spans.iter().map(|span| &text[span.clone()]).collect()
}

/// Assert that `detector` finds exactly `expected` in `text`, logging both.
fn assert_finds(
    log: &mut File,
    detector: fn(&str) -> Vec<Range<usize>>,
    text: &str,
    expected: &[&str],
) -> TestResult {
    let found = texts(text, &detector(text));
    writeln!(log, "{text:?}: {found:?}")?;
    assert_eq!(found, expected, "{text:?}");
    Ok(())
}

// ================================================================== tests

/// `glued_before`: a number is the tail of a longer one only when a digit
/// precedes it, directly or across one separator (`12-3456`, `1.234`).
/// After a letter, the separator is ordinary punctuation: `ABA/021000021` and
/// `Tel.415-555-0132` carry a whole routing number and a whole phone number,
/// which the detectors must find. A short number after a separator near the
/// end of the text is scanned without reading past it.
#[test]
fn numbers_after_punctuation_that_follows_a_letter_are_not_glued() {
    run_logged(
        "numbers_after_punctuation_that_follows_a_letter_are_not_glued",
        |log| {
            for text in [
                "ABA/021000021",
                "routing.021000021 (wire)",
                "acct,021000021",
            ] {
                assert_finds(log, detectors::find_routing_numbers, text, &["021000021"])?;
            }
            assert_finds(
                log,
                detectors::find_phone_numbers,
                "Tel.415-555-0132",
                &["415-555-0132"],
            )?;
            assert_finds(
                log,
                detectors::find_phone_numbers,
                "fax/212.555.0199 ext",
                &["212.555.0199"],
            )?;
            // A digit before the separator still glues: the tail of a longer
            // number is never matched on its own.
            assert_finds(log, detectors::find_routing_numbers, "7/021000021", &[])?;
            assert_finds(log, detectors::find_phone_numbers, "9.415-555-0132", &[])?;
            for text in ["a-1", "x/12", "no.7", "-1", "a,12"] {
                for pattern in ShieldPattern::ALL {
                    let spans = pattern.detect(text);
                    writeln!(log, "{pattern} {text:?}: {spans:?}")?;
                    assert!(spans.is_empty(), "{pattern} matched {text:?}");
                }
            }
            Ok(())
        },
    );
}

/// `iban_checksum_is_valid`: ISO 13616 makes an IBAN a country code, two
/// check digits and a BBAN of at least one character, so fewer than five
/// characters are never valid, even when their MOD 97-10 remainder happens to
/// be 1 (`AA75` rotated is `101075`, and `101075 mod 97 = 1`). Inputs too
/// short to hold check digits are rejected, not sliced.
#[test]
fn iban_checksum_requires_a_bban() {
    run_logged("iban_checksum_requires_a_bban", |log| {
        for short in [&b"AA75"[..], b"aa75", b"", b"D", b"DE", b"DE8", b"DE89"] {
            let valid = detectors::iban_checksum_is_valid(short);
            writeln!(log, "{:?}: {valid}", String::from_utf8_lossy(short))?;
            assert!(!valid, "{:?}", String::from_utf8_lossy(short));
        }
        // Positive control: the registry's German example.
        assert!(detectors::iban_checksum_is_valid(b"DE89370400440532013000"));
        Ok(())
    });
}

/// Module documentation: "a value that follows a full-width colon or a CJK
/// label is still found". A bare nine-digit taxpayer id needs a context word
/// within 40 bytes before it on the same line; when that window starts inside
/// a multi-byte character, the window starts at the next character instead of
/// splitting it.
#[test]
fn tax_id_context_window_starting_inside_a_character_still_finds_the_id() {
    run_logged(
        "tax_id_context_window_starting_inside_a_character_still_finds_the_id",
        |log| {
            let text = "法人顧客の納税者番号（SSN）：123456789";
            let pos = text.find("123456789").ok_or("fixture has no id")?;
            // Fixture check: the 40-byte window starts inside `法`.
            assert!(
                !text.is_char_boundary(pos - 40),
                "window start {}",
                pos - 40
            );
            assert_finds(log, detectors::find_tax_ids, text, &["123456789"])?;
            let mut session = ShieldSession::new(
                vec![ShieldPattern::TaxIdEinSsn],
                TokenKey::from_bytes([7; 32]),
            );
            let (shielded, report) = session.tokenize_text(text)?;
            writeln!(log, "shielded: {shielded}")?;
            assert!(!shielded.contains("123456789"), "{shielded}");
            assert_eq!(report.count(ShieldPattern::TaxIdEinSsn), 1);
            Ok(())
        },
    );
}

/// `find_tax_ids`: a formatted SSN or ITIN is `ddd-dd-dddd` or `ddd dd dddd`,
/// three groups that are all digits. A serial cut short at the end of the
/// text, a serial with letters, and a number grouped `123 45 67 89` are not
/// taxpayer ids, and none of them is read past its end or converted from a
/// non-digit.
#[test]
fn formatted_ssn_needs_all_nine_digits() {
    run_logged("formatted_ssn_needs_all_nine_digits", |log| {
        for text in ["SSN 123-45-678", "part 123-45-67AB", "call 123 45 67 89"] {
            assert_finds(log, detectors::find_tax_ids, text, &[])?;
        }
        // Positive controls, one per separator.
        assert_finds(
            log,
            detectors::find_tax_ids,
            "SSN 123-45-6789",
            &["123-45-6789"],
        )?;
        assert_finds(
            log,
            detectors::find_tax_ids,
            "SSN 123 45 6789.",
            &["123 45 6789"],
        )?;
        Ok(())
    });
}

/// `find_emails`: an address is a local part, `@` and a domain of at least
/// two labels. An `@` with nothing after it, as at the end of a streamed
/// chunk cut right after the at-sign, has no domain: nothing is matched,
/// nothing is read past the text, and a session shields the chunk unchanged.
#[test]
fn an_at_sign_at_the_end_of_the_text_is_not_an_email() {
    run_logged("an_at_sign_at_the_end_of_the_text_is_not_an_email", |log| {
        for text in ["Reply to ops@", "ops@"] {
            assert_finds(log, detectors::find_emails, text, &[])?;
        }
        // Positive controls: a dotted local part before sentence punctuation,
        // and an address at the very end of the text.
        assert_finds(
            log,
            detectors::find_emails,
            "mail first.last@example.com.",
            &["first.last@example.com"],
        )?;
        assert_finds(
            log,
            detectors::find_emails,
            "to ops@example.org",
            &["ops@example.org"],
        )?;
        let mut session = ShieldSession::new(
            vec![ShieldPattern::CrmContactPii],
            TokenKey::from_bytes([5; 32]),
        );
        let (shielded, report) = session.tokenize_text("Reply to ops@")?;
        writeln!(log, "shielded: {shielded}")?;
        assert_eq!(shielded, "Reply to ops@");
        assert_eq!(report.total(), 0);
        Ok(())
    });
}

/// `find_phone_numbers`: an international number is `+` and 8 to 15 digits
/// with optional *single* separators between digit groups, and
/// `digit_after_separator` exists so a trailing separator is never
/// swallowed. Text after the number that starts with a run of separators (a
/// dash used as punctuation, a range of extensions) is not part of it.
#[test]
fn an_international_number_ends_before_a_run_of_separators() {
    run_logged(
        "an_international_number_ends_before_a_run_of_separators",
        |log| {
            assert_finds(
                log,
                detectors::find_phone_numbers,
                "Call +1 415 555 0132 -- 7 days a week",
                &["+1 415 555 0132"],
            )?;
            // Joined to the range, the digits would exceed E.164's 15 and the
            // number would be lost altogether.
            assert_finds(
                log,
                detectors::find_phone_numbers,
                "+44 20 7946 0958 - 0959 are both ours",
                &["+44 20 7946 0958"],
            )?;
            Ok(())
        },
    );
}

/// `find_signatory_names`: "`/s/` may follow other text on the line
/// (`Signed: /s/ Jane`)". The name after a conformed signature is found
/// wherever the `/s/` sits on the line, and only the name is matched.
#[test]
fn a_conformed_signature_after_other_text_names_the_signer() {
    run_logged(
        "a_conformed_signature_after_other_text_names_the_signer",
        |log| {
            let detector = detectors::find_signatory_names;
            assert_finds(log, detector, "Signed: /s/ Jane Doe", &["Jane Doe"])?;
            assert_finds(
                log,
                detector,
                "Buyer: /s/ Maria van der Berg (CEO)",
                &["Maria van der Berg"],
            )?;
            let block = "IN WITNESS WHEREOF the parties sign below.\n\
                         Signed: /s/ Jane Doe\n\
                         Title: Chief Financial Officer\n";
            assert_finds(log, detector, block, &["Jane Doe"])?;
            Ok(())
        },
    );
}

/// `find_signatory_names`: a weak label (`Name:`) introduces a name only when
/// a signature-block cue is within `BLOCK_RADIUS` (six) lines of it. The
/// radius is symmetric: a cue six lines below counts like one six lines
/// above, and a cue seven lines away on either side does not.
#[test]
fn a_block_cue_counts_within_six_lines_on_either_side() {
    run_logged(
        "a_block_cue_counts_within_six_lines_on_either_side",
        |log| {
            let filler = |lines: usize| "Account details follow.\n".repeat(lines);
            let label = "Name: Jane Doe\n";
            let cue = "Title: Chief Financial Officer\n";
            for (gap, expected) in [(5, &["Jane Doe"][..]), (6, &[][..])] {
                // `gap` filler lines put the cue `gap + 1` lines away.
                let below = format!("{label}{}{cue}", filler(gap));
                let above = format!("{cue}{}{label}", filler(gap));
                assert_finds(log, detectors::find_signatory_names, &below, expected)?;
                assert_finds(log, detectors::find_signatory_names, &above, expected)?;
            }
            Ok(())
        },
    );
}

/// `ShieldSession::patterns`: "The patterns this session applies." The
/// accessor reports exactly the patterns the session was built with, in that
/// order, and they are the ones it applies: an IBAN and an email are
/// tokenized, a routing number outside the set is left as it is.
#[test]
fn a_session_reports_the_patterns_it_applies() {
    run_logged("a_session_reports_the_patterns_it_applies", |log| {
        let patterns = vec![ShieldPattern::CrmContactPii, ShieldPattern::Iban];
        let mut session = ShieldSession::new(patterns.clone(), TokenKey::from_bytes([3; 32]));
        writeln!(log, "{session:?}")?;
        assert_eq!(session.patterns(), patterns.as_slice());
        let text = "Pay DE89370400440532013000 via 021000021, receipt to ap@example.com";
        let (shielded, report) = session.tokenize_text(text)?;
        writeln!(log, "shielded: {shielded}")?;
        assert_eq!(report.count(ShieldPattern::Iban), 1);
        assert_eq!(report.count(ShieldPattern::CrmContactPii), 1);
        assert_eq!(report.count(ShieldPattern::RoutingNumber), 0);
        assert!(!shielded.contains("DE89370400440532013000"), "{shielded}");
        assert!(!shielded.contains("ap@example.com"), "{shielded}");
        assert!(shielded.contains("021000021"), "{shielded}");
        assert_eq!(session.patterns(), patterns.as_slice());
        let empty = ShieldSession::new(Vec::new(), TokenKey::from_bytes([3; 32]));
        assert!(empty.patterns().is_empty());
        Ok(())
    });
}
