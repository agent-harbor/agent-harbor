// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for Slack-Chat M1.
//!
//! Two tests:
//! - `slack_signature_verification` — checks the
//!   `verify_signature` impl against Slack's documented vector and
//!   exercises every rejection path.
//! - `slack_block_kit_render` — round-trips the Markdown corpus
//!   listed in the M1 spec brief through
//!   [`super::block_kit::render_markdown_to_blocks`] and asserts the
//!   produced JSON parses as Block Kit (every block has a `type`).

use super::block_kit::render_markdown_to_blocks;
use super::signature::{
    SLACK_REPLAY_WINDOW_SECS, SignatureError, compute_signature, verify_signature,
};

/// Slack's documented signature vector
/// (<https://api.slack.com/authentication/verifying-requests-from-slack>):
///
/// Signing secret: `8f742231b10e8888abcd99yyyzzz85a5`
/// Timestamp:      `1531420618`
/// Body:           the URL-encoded slash-command payload below.
/// Expected:       `v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503`
const DOC_SECRET: &[u8] = b"8f742231b10e8888abcd99yyyzzz85a5";
const DOC_TIMESTAMP: &str = "1531420618";
const DOC_BODY: &str = "token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
const DOC_EXPECTED: &str = "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503";

/// Treat "now" as the documented timestamp so the replay-window
/// check passes; the vector is from 2018 and would otherwise be
/// rejected.
fn doc_now() -> i64 {
    DOC_TIMESTAMP.parse().unwrap()
}

#[test]
fn slack_signature_verification() {
    // Sanity-check the test helper against the documented vector.
    let sig = compute_signature(DOC_SECRET, DOC_TIMESTAMP, DOC_BODY.as_bytes());
    assert_eq!(
        sig, DOC_EXPECTED,
        "compute_signature must produce the doc vector"
    );

    // Happy path: documented vector verifies.
    verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        DOC_EXPECTED,
        doc_now(),
    )
    .expect("documented Slack vector must verify");

    // Body tampering: flipping a byte rejects.
    let mut tampered = DOC_BODY.as_bytes().to_vec();
    tampered[0] ^= 0x01;
    let err = verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        &tampered,
        DOC_EXPECTED,
        doc_now(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SignatureError::Mismatch,
        "body tampering must yield Mismatch"
    );

    // Timestamp drift: 6 minutes in the future is outside the
    // 5-minute window and must reject.
    let far_future = doc_now() + SLACK_REPLAY_WINDOW_SECS + 60;
    let err = verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        DOC_EXPECTED,
        far_future,
    )
    .unwrap_err();
    match err {
        SignatureError::TimestampOutsideWindow { delta_secs } => {
            assert!(delta_secs > SLACK_REPLAY_WINDOW_SECS);
        }
        other => panic!("expected TimestampOutsideWindow, got {other:?}"),
    }

    // Wrong secret: rejects with Mismatch.
    let err = verify_signature(
        b"wrong-signing-secret",
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        DOC_EXPECTED,
        doc_now(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SignatureError::Mismatch,
        "wrong secret must yield Mismatch"
    );

    // Missing v0= prefix: rejects with MissingVersionPrefix.
    let no_prefix = DOC_EXPECTED.trim_start_matches("v0=");
    let err = verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        no_prefix,
        doc_now(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SignatureError::MissingVersionPrefix,
        "signature without v0= prefix must reject"
    );

    // Malformed hex: rejects with Malformed.
    let err = verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        "v0=zzzz",
        doc_now(),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SignatureError::Malformed,
        "non-hex signature must reject"
    );

    // Empty signature header: rejects.
    let err = verify_signature(
        DOC_SECRET,
        DOC_TIMESTAMP,
        DOC_BODY.as_bytes(),
        "",
        doc_now(),
    )
    .unwrap_err();
    assert_eq!(err, SignatureError::MissingVersionPrefix);

    // Invalid timestamp header: rejects.
    let err = verify_signature(
        DOC_SECRET,
        "not-a-number",
        DOC_BODY.as_bytes(),
        DOC_EXPECTED,
        doc_now(),
    )
    .unwrap_err();
    match err {
        SignatureError::InvalidTimestamp(_) => {}
        other => panic!("expected InvalidTimestamp, got {other:?}"),
    }
}

#[test]
fn slack_block_kit_render() {
    let md = r#"# Welcome

This is a *bold* paragraph with `inline code` and a link to [Slack](https://slack.com).

```rust
fn main() {
    println!("hello");
}
```

- First bullet
- Second bullet with **strong** text
- Third bullet

A direct mention of <@U12345> works inline.
"#;

    let blocks = render_markdown_to_blocks(md);
    assert!(
        !blocks.is_empty(),
        "Markdown corpus must produce at least one block"
    );

    // Every block must have a `type` field.
    for (i, block) in blocks.iter().enumerate() {
        let kind = block
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("block #{i} must have a string `type` field: {block}"));
        // Block Kit's known top-level block types we emit.
        assert!(
            matches!(
                kind,
                "header" | "section" | "rich_text" | "divider" | "context"
            ),
            "block #{i} has unexpected type {kind:?}"
        );
    }

    // The heading must render as a `header` block.
    assert_eq!(
        blocks[0].get("type").and_then(|v| v.as_str()),
        Some("header"),
        "first block must be the rendered ATX heading"
    );
    let header_text = blocks[0].pointer("/text/text").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(header_text, "Welcome", "heading text must round-trip");

    // The fenced code block must produce a section with a mrkdwn
    // body containing triple-backticks.
    let has_code_section = blocks.iter().any(|b| {
        if b.get("type").and_then(|v| v.as_str()) != Some("section") {
            return false;
        }
        b.pointer("/text/text")
            .and_then(|v| v.as_str())
            .map(|s| s.contains("```") && s.contains("println!"))
            .unwrap_or(false)
    });
    assert!(
        has_code_section,
        "fenced code block must produce a section with ``` markers"
    );

    // The bullet list must produce a `rich_text` block with a
    // `rich_text_list` child of `style=bullet`.
    let bullet_block = blocks
        .iter()
        .find(|b| b.get("type").and_then(|v| v.as_str()) == Some("rich_text"))
        .expect("bullet list must produce a rich_text block");
    let list_kind = bullet_block.pointer("/elements/0/type").and_then(|v| v.as_str());
    assert_eq!(list_kind, Some("rich_text_list"));
    let list_style = bullet_block.pointer("/elements/0/style").and_then(|v| v.as_str());
    assert_eq!(list_style, Some("bullet"));

    // The link must serialize to Slack mrkdwn `<url|text>` form
    // inside the first paragraph's section.
    let bold_section = blocks
        .iter()
        .find(|b| {
            b.get("type").and_then(|v| v.as_str()) == Some("section")
                && b.pointer("/text/text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.contains("bold"))
                    .unwrap_or(false)
        })
        .expect("bold paragraph must produce a section");
    let bold_text = bold_section.pointer("/text/text").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        bold_text.contains("<https://slack.com|Slack>"),
        "Markdown link must render as Slack mrkdwn <url|text>; got {bold_text:?}"
    );
    assert!(
        bold_text.contains("`inline code`"),
        "inline code must round-trip in mrkdwn"
    );
}
