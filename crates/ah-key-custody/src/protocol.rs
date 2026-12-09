// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The custodian's wire protocol: one greeting, then one request line and one
//! response line per exchange. Every line ends in `\n` and is at most
//! [`MAX_LINE`] bytes.
//!
//! ```text
//! custodian -> client   AH-KEY-CUSTODY/1 READY
//! client -> custodian   MAC <hex message>
//!                     | SEARCH <hex query>
//!                     | FETCH <decimal id>
//!                     | DEBUG
//!                     | DECISION-CREATE <hex name>
//!                     | DECISION-SIGN <hex name> <hex message> <hex prompt>
//!                     | DECISION-DELETE <hex name>
//! custodian -> client   SERVED <hex HMAC-SHA256>
//!                     | CONTENT <hex masked bytes>
//!                     | DECISION-KEY <hex SEC1 point>
//!                     | SIGNATURE <hex r || s>
//!                     | DONE
//!                     | REFUSED <code> <detail>
//! ```
//!
//! The `DECISION-*` requests are the Linux decision helper of
//! `specs/Interactive-Login-Requests.md` APR-AREQ12 and APR-AREQ14: an
//! approval front-end's decision key lives in the TPM, and the broker signs
//! with it only after polkit has authenticated the person
//! ([`crate::decision`]).
//!
//! `MAC` is the SDS13 proof that the caller was served a key operation (an
//! HMAC under the key, never the key). `SEARCH`, `FETCH` and `DEBUG` are the
//! SDS21 custody-service queries: their answers are **masked** and **charged to
//! the caller's read budget**, and no answer — to any request type, including
//! a malformed or unknown one — ever carries key bytes (see
//! [`crate::service`]).
//!
//! The greeting exists so a client sends its request only after the
//! custodian has accepted the connection and armed per-message credentials on
//! it; a request sent earlier could arrive without them.

use std::fmt;

/// The greeting line the custodian sends first, without its newline.
pub const GREETING: &str = "AH-KEY-CUSTODY/1 READY";

/// The longest line either side accepts, newline included.
pub const MAX_LINE: usize = 4096;

/// The longest message a `MAC` request may carry.
pub const MAX_MESSAGE: usize = 1024;

/// The longest prompt a `DECISION-SIGN` request may carry.
pub const MAX_PROMPT: usize = 512;

/// A client request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// HMAC the message under the read key (the SDS13 served-proof).
    Mac(Vec<u8>),
    /// Search sensitive content for a query; the answer is a masked snippet,
    /// charged to the read budget as a snippet (SDS21).
    Search(Vec<u8>),
    /// Fetch one stored content entry by id; the answer is masked content,
    /// charged to the read budget as a session plus its bytes (SDS21).
    Fetch(u64),
    /// A debug/introspection request. It is answered with a masked status
    /// that never contains key material, so the presence of a debug verb
    /// cannot be used to extract the key (SDS21).
    Debug,
    /// Create the decision key of approval front-end `name` (APR-AREQ14).
    DecisionCreate {
        /// The front-end's name.
        name: String,
    },
    /// Sign `message` with `name`'s decision key once polkit has
    /// authenticated the person; `prompt` says what is being decided.
    DecisionSign {
        /// The front-end's name.
        name: String,
        /// The bytes to sign (ECDSA P-256 with SHA-256).
        message: Vec<u8>,
        /// What the person is confirming.
        prompt: String,
    },
    /// Delete `name`'s decision key; nothing to delete is not an error.
    DecisionDelete {
        /// The front-end's name.
        name: String,
    },
}

/// Decode a hex field of a request line into UTF-8 text.
fn hex_text(field: &str, what: &str) -> Result<String, String> {
    let bytes = hex::decode(field).map_err(|_| format!("the {what} is not hex"))?;
    String::from_utf8(bytes).map_err(|_| format!("the {what} is not UTF-8"))
}

impl Request {
    /// Parse one request line (without its newline). An unrecognized verb is
    /// an error, which a custodian turns into [`RefusalCode::Malformed`].
    pub fn parse(line: &str) -> Result<Self, String> {
        if let Some(hex_message) = line.strip_prefix("MAC ") {
            let message =
                hex::decode(hex_message).map_err(|_| "the message is not hex".to_string())?;
            if message.len() > MAX_MESSAGE {
                return Err(format!("the message exceeds {MAX_MESSAGE} bytes"));
            }
            return Ok(Self::Mac(message));
        }
        if let Some(hex_query) = line.strip_prefix("SEARCH ") {
            let query = hex::decode(hex_query).map_err(|_| "the query is not hex".to_string())?;
            if query.len() > MAX_MESSAGE {
                return Err(format!("the query exceeds {MAX_MESSAGE} bytes"));
            }
            return Ok(Self::Search(query));
        }
        if let Some(id) = line.strip_prefix("FETCH ") {
            let id = id.parse::<u64>().map_err(|_| "the id is not a number".to_string())?;
            return Ok(Self::Fetch(id));
        }
        if line == "DEBUG" {
            return Ok(Self::Debug);
        }
        if let Some(name) = line.strip_prefix("DECISION-CREATE ") {
            return Ok(Self::DecisionCreate {
                name: hex_text(name, "name")?,
            });
        }
        if let Some(name) = line.strip_prefix("DECISION-DELETE ") {
            return Ok(Self::DecisionDelete {
                name: hex_text(name, "name")?,
            });
        }
        if let Some(fields) = line.strip_prefix("DECISION-SIGN ") {
            let mut parts = fields.split(' ');
            let (Some(name), Some(message), Some(prompt), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err("DECISION-SIGN takes a name, a message and a prompt".to_string());
            };
            let message = hex::decode(message).map_err(|_| "the message is not hex".to_string())?;
            if message.len() > MAX_MESSAGE {
                return Err(format!("the message exceeds {MAX_MESSAGE} bytes"));
            }
            let prompt = hex_text(prompt, "prompt")?;
            if prompt.len() > MAX_PROMPT {
                return Err(format!("the prompt exceeds {MAX_PROMPT} bytes"));
            }
            return Ok(Self::DecisionSign {
                name: hex_text(name, "name")?,
                message,
                prompt,
            });
        }
        Err("unknown request".to_string())
    }

    /// The request line, without its newline.
    pub fn encode(&self) -> String {
        match self {
            Self::Mac(message) => format!("MAC {}", hex::encode(message)),
            Self::Search(query) => format!("SEARCH {}", hex::encode(query)),
            Self::Fetch(id) => format!("FETCH {id}"),
            Self::Debug => "DEBUG".to_string(),
            Self::DecisionCreate { name } => format!("DECISION-CREATE {}", hex::encode(name)),
            Self::DecisionSign {
                name,
                message,
                prompt,
            } => format!(
                "DECISION-SIGN {} {} {}",
                hex::encode(name),
                hex::encode(message),
                hex::encode(prompt)
            ),
            Self::DecisionDelete { name } => format!("DECISION-DELETE {}", hex::encode(name)),
        }
    }
}

/// Why a custodian refused a request. The codes are stable: tests and the
/// spec's results table name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    /// The request is not one the protocol knows.
    Malformed,
    /// The kernel attached no sender identity to the request, or the request
    /// arrived in pieces from different senders.
    NoSenderIdentity,
    /// The sender exited before it was identified, so whatever holds its pid
    /// now is not the sender.
    PeerExited,
    /// The sender runs as another user than the one this custodian serves.
    WrongUser,
    /// The sender's executable is not a pinned Agent Harbor build.
    NotPinned,
    /// The sender's executable file was deleted after it was started.
    ExecutableDeleted,
    /// The sender is being traced (`ptrace`): another process controls it.
    Traced,
    /// The system lets any same-user process trace any other (Yama
    /// `ptrace_scope` 0), so no peer check survives a later attach.
    PtraceUnrestricted,
    /// The sender maps executable code from outside the trusted store
    /// (`LD_PRELOAD`, a `memfd`, anonymous executable memory).
    ForeignCode,
    /// The custodian could not inspect the sender.
    InspectionFailed,
    /// The client is not signed by the pinned signer (Windows).
    NotSigned,
    /// The caller's read budget for the window is exhausted (an agent, which
    /// never steps up, gets this; see SDS6).
    BudgetExhausted,
    /// The read needs a step-up the caller has not performed (a human path;
    /// the UIs turn this into a step-up prompt; see SDS6).
    StepUpRequired,
    /// There is no decision key of that name (APR-AREQ14).
    NoDecisionKey,
    /// A decision key of that name exists already.
    DecisionKeyExists,
    /// polkit did not authenticate the person, so nothing was signed.
    NotConfirmed,
    /// The custodian cannot reach a TPM, or the TPM refused the key.
    NoTpm,
    /// No polkit authentication agent can ask the person.
    NoPolkitAgent,
}

impl RefusalCode {
    /// The code's wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::NoSenderIdentity => "no-sender-identity",
            Self::PeerExited => "peer-exited",
            Self::WrongUser => "wrong-user",
            Self::NotPinned => "not-pinned",
            Self::ExecutableDeleted => "executable-deleted",
            Self::Traced => "traced",
            Self::PtraceUnrestricted => "ptrace-unrestricted",
            Self::ForeignCode => "foreign-code",
            Self::InspectionFailed => "inspection-failed",
            Self::NotSigned => "not-signed",
            Self::BudgetExhausted => "budget-exhausted",
            Self::StepUpRequired => "step-up-required",
            Self::NoDecisionKey => "no-decision-key",
            Self::DecisionKeyExists => "decision-key-exists",
            Self::NotConfirmed => "not-confirmed",
            Self::NoTpm => "no-tpm",
            Self::NoPolkitAgent => "no-polkit-agent",
        }
    }

    /// Every code, for parsing.
    pub const ALL: [Self; 18] = [
        Self::Malformed,
        Self::NoSenderIdentity,
        Self::PeerExited,
        Self::WrongUser,
        Self::NotPinned,
        Self::ExecutableDeleted,
        Self::Traced,
        Self::PtraceUnrestricted,
        Self::ForeignCode,
        Self::InspectionFailed,
        Self::NotSigned,
        Self::BudgetExhausted,
        Self::StepUpRequired,
        Self::NoDecisionKey,
        Self::DecisionKeyExists,
        Self::NotConfirmed,
        Self::NoTpm,
        Self::NoPolkitAgent,
    ];

    /// The code a wire spelling names.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == text)
    }
}

impl fmt::Display for RefusalCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refusal: its code and a human-readable detail. The detail names paths
/// and pids, never key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What kind of refusal.
    pub code: RefusalCode,
    /// Why, for the log and the client.
    pub detail: String,
}

impl Refusal {
    /// A refusal with `code` and `detail`.
    pub fn new(code: RefusalCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

/// A custodian's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// The request was served: the MAC under the read key (the SDS13
    /// served-proof — an HMAC, never the key).
    Served([u8; 32]),
    /// Masked content, hex-encoded (an SDS21 `SEARCH`/`FETCH`/`DEBUG` answer).
    /// It is hex-encoded so arbitrary masked bytes cannot forge a second line,
    /// and it carries only masked content, never key material.
    Content(Vec<u8>),
    /// A decision key's public half: a P-256 point, uncompressed SEC1.
    DecisionKey(Vec<u8>),
    /// A decision signature: ECDSA P-256, the 64-byte `r || s`.
    Signature(Vec<u8>),
    /// The request was done and answers nothing more.
    Done,
    /// The request was refused.
    Refused(Refusal),
}

impl Response {
    /// The response line, without its newline. Line breaks in a detail are
    /// replaced so a detail cannot forge a second line.
    pub fn encode(&self) -> String {
        match self {
            Self::Served(mac) => format!("SERVED {}", hex::encode(mac)),
            Self::Content(bytes) => format!("CONTENT {}", hex::encode(bytes)),
            Self::DecisionKey(bytes) => format!("DECISION-KEY {}", hex::encode(bytes)),
            Self::Signature(bytes) => format!("SIGNATURE {}", hex::encode(bytes)),
            Self::Done => "DONE".to_string(),
            Self::Refused(refusal) => format!(
                "REFUSED {} {}",
                refusal.code,
                refusal.detail.replace(['\n', '\r'], " ")
            ),
        }
    }

    /// Parse a response line (without its newline).
    pub fn parse(line: &str) -> Result<Self, String> {
        if let Some(hex_mac) = line.strip_prefix("SERVED ") {
            let bytes = hex::decode(hex_mac).map_err(|_| "the MAC is not hex".to_string())?;
            let mac: [u8; 32] =
                bytes.try_into().map_err(|_| "the MAC is not 32 bytes".to_string())?;
            return Ok(Self::Served(mac));
        }
        if let Some(hex_content) = line.strip_prefix("CONTENT ") {
            let bytes =
                hex::decode(hex_content).map_err(|_| "the content is not hex".to_string())?;
            return Ok(Self::Content(bytes));
        }
        if let Some(hex_key) = line.strip_prefix("DECISION-KEY ") {
            let bytes = hex::decode(hex_key).map_err(|_| "the key is not hex".to_string())?;
            return Ok(Self::DecisionKey(bytes));
        }
        if let Some(hex_signature) = line.strip_prefix("SIGNATURE ") {
            let bytes =
                hex::decode(hex_signature).map_err(|_| "the signature is not hex".to_string())?;
            return Ok(Self::Signature(bytes));
        }
        if line == "DONE" {
            return Ok(Self::Done);
        }
        if let Some(rest) = line.strip_prefix("REFUSED ") {
            let (code, detail) = rest.split_once(' ').unwrap_or((rest, ""));
            let code = RefusalCode::parse(code).ok_or_else(|| format!("unknown code {code}"))?;
            return Ok(Self::Refused(Refusal::new(code, detail)));
        }
        Err("not a response line".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_bad_ones_are_rejected() {
        for request in [
            Request::Mac(b"challenge".to_vec()),
            Request::Search(b"needle".to_vec()),
            Request::Fetch(42),
            Request::Debug,
        ] {
            assert_eq!(
                Request::parse(&request.encode()),
                Ok(request.clone()),
                "{request:?}"
            );
        }
        assert!(Request::parse("GET key").is_err());
        assert!(Request::parse("MAC zz").is_err());
        assert!(Request::parse("SEARCH zz").is_err());
        assert!(Request::parse("FETCH notanumber").is_err());
        assert!(Request::parse("DEBUG now").is_err());
        let too_long = format!("MAC {}", "00".repeat(MAX_MESSAGE + 1));
        assert!(Request::parse(&too_long).is_err());
        assert!(Request::parse(&format!("MAC {}", "00".repeat(MAX_MESSAGE))).is_ok());
    }

    #[test]
    fn responses_round_trip() {
        let served = Response::Served([9u8; 32]);
        assert_eq!(Response::parse(&served.encode()), Ok(served));
        let content = Response::Content(b"[redacted:openai-key] rest".to_vec());
        assert_eq!(Response::parse(&content.encode()), Ok(content));
        for code in RefusalCode::ALL {
            let refused = Response::Refused(Refusal::new(code, "pid 42 runs /tmp/x"));
            assert_eq!(Response::parse(&refused.encode()), Ok(refused));
        }
        assert!(Response::parse("SERVED 00").is_err());
        assert!(Response::parse("CONTENT zz").is_err());
        assert!(Response::parse("REFUSED no-such-code x").is_err());
    }

    #[test]
    fn a_detail_cannot_inject_a_second_line() {
        let refused = Response::Refused(Refusal::new(
            RefusalCode::NotPinned,
            "path /tmp/a\nSERVED 00",
        ));
        let line = refused.encode();
        assert!(!line.contains('\n'));
        assert!(matches!(Response::parse(&line), Ok(Response::Refused(_))));
    }
}
