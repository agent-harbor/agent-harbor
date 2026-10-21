// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What both transports hand back, and the one function that interprets it.

use crate::contract::Envelope;
use crate::error::GuiAssertError;

/// An exit code and the envelope that came with it: the CLI child's exit
/// status and stdout line, or a serve `result`'s `exit` and `envelope`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawOutcome {
    pub(crate) exit: i64,
    pub(crate) envelope: serde_json::Value,
}

/// Turn a raw outcome into the verb's `data`, or the typed error.
///
/// Both transports end here, so a byte-identical envelope parses identically
/// whichever transport carried it (GuiAssert spec §8.3). The exit code must
/// agree with the envelope's `ok` flag; when it does not, neither is trusted.
pub(crate) fn interpret(
    verb: &str,
    outcome: RawOutcome,
    binary: &str,
) -> Result<serde_json::Value, GuiAssertError> {
    let envelope =
        Envelope::from_value(outcome.envelope).map_err(|why| GuiAssertError::Internal {
            verb: verb.to_string(),
            message: why,
        })?;
    let reported_verb = if envelope.verb.is_empty() {
        verb
    } else {
        envelope.verb.as_str()
    };
    match envelope.outcome {
        Ok(data) if outcome.exit == 0 => Ok(data),
        Ok(_) => Err(GuiAssertError::Internal {
            verb: reported_verb.to_string(),
            message: format!("exit code {} with an \"ok\": true envelope", outcome.exit),
        }),
        Err(error) if outcome.exit == 0 => Err(GuiAssertError::Internal {
            verb: reported_verb.to_string(),
            message: format!("exit code 0 with a failure envelope: {}", error.message),
        }),
        Err(error) => Err(GuiAssertError::from_failure(
            outcome.exit,
            reported_verb,
            &error,
            binary,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_and_ok_flag_must_agree() {
        let ok = serde_json::json!({"ok": true, "verb": "click", "data": {}});
        assert!(
            interpret(
                "click",
                RawOutcome {
                    exit: 0,
                    envelope: ok.clone()
                },
                "g"
            )
            .is_ok()
        );
        let err = interpret(
            "click",
            RawOutcome {
                exit: 5,
                envelope: ok,
            },
            "g",
        )
        .unwrap_err();
        assert_eq!(err.code(), "internal");

        let failure = serde_json::json!({
            "ok": false, "verb": "click",
            "error": {"code": 5, "kind": "backend-error", "message": "m",
                      "reason": "input-failed", "remedy": null, "details": null}
        });
        let err = interpret(
            "click",
            RawOutcome {
                exit: 0,
                envelope: failure.clone(),
            },
            "g",
        )
        .unwrap_err();
        assert_eq!(err.code(), "internal");
        let err = interpret(
            "click",
            RawOutcome {
                exit: 5,
                envelope: failure,
            },
            "g",
        )
        .unwrap_err();
        assert_eq!(err.code(), "operation-failed");
    }
}
