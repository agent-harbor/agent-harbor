// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The custodian's wire protocol: one greeting, then one request line and one
//! response line per exchange. Every line ends in `\n` and is at most
//! [`MAX_LINE`] bytes.
//!
//! ```text
//! custodian -> client   AH-KEY-CUSTODY/1 READY
//! client -> custodian   MAC <hex message>
//! custodian -> client   SERVED <hex HMAC-SHA256>
//!                     | REFUSED <code> <detail>
//! ```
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

/// A client request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// HMAC the message under the read key.
    Mac(Vec<u8>),
}

impl Request {
    /// Parse one request line (without its newline).
    pub fn parse(line: &str) -> Result<Self, String> {
        let Some(hex_message) = line.strip_prefix("MAC ") else {
            return Err("unknown request".to_string());
        };
        let message = hex::decode(hex_message).map_err(|_| "the message is not hex".to_string())?;
        if message.len() > MAX_MESSAGE {
            return Err(format!("the message exceeds {MAX_MESSAGE} bytes"));
        }
        Ok(Self::Mac(message))
    }

    /// The request line, without its newline.
    pub fn encode(&self) -> String {
        match self {
            Self::Mac(message) => format!("MAC {}", hex::encode(message)),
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
        }
    }

    /// Every code, for parsing.
    pub const ALL: [Self; 11] = [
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
    /// The request was served: the MAC under the read key.
    Served([u8; 32]),
    /// The request was refused.
    Refused(Refusal),
}

impl Response {
    /// The response line, without its newline. Line breaks in a detail are
    /// replaced so a detail cannot forge a second line.
    pub fn encode(&self) -> String {
        match self {
            Self::Served(mac) => format!("SERVED {}", hex::encode(mac)),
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
        let request = Request::Mac(b"challenge".to_vec());
        assert_eq!(Request::parse(&request.encode()), Ok(request));
        assert!(Request::parse("GET key").is_err());
        assert!(Request::parse("MAC zz").is_err());
        let too_long = format!("MAC {}", "00".repeat(MAX_MESSAGE + 1));
        assert!(Request::parse(&too_long).is_err());
        assert!(Request::parse(&format!("MAC {}", "00".repeat(MAX_MESSAGE))).is_ok());
    }

    #[test]
    fn responses_round_trip() {
        let served = Response::Served([9u8; 32]);
        assert_eq!(Response::parse(&served.encode()), Ok(served));
        for code in RefusalCode::ALL {
            let refused = Response::Refused(Refusal::new(code, "pid 42 runs /tmp/x"));
            assert_eq!(Response::parse(&refused.encode()), Ok(refused));
        }
        assert!(Response::parse("SERVED 00").is_err());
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
