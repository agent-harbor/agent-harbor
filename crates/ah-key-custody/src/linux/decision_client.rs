// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client side of the broker's decision service
//! (`specs/Interactive-Login-Requests.md` APR-AREQ14): how `ah approvals`
//! reaches an approval front-end's decision key on Linux. One connection per
//! request, as the broker judges each request by the process that sent it.
//!
//! Every refusal is read into a reason that names what is missing
//! (APR-AREQ12: "no TPM", "no polkit agent"), and a broker that is not there
//! names its socket and the NixOS option that brings it up (APR-AREQ15).

use std::path::{Path, PathBuf};

use super::broker::Client;
use crate::protocol::{Refusal, RefusalCode, Request, Response};

/// The broker's socket where the NixOS module puts it.
pub const DEFAULT_SOCKET: &str = "/run/ah-key-custody/custody.sock";

/// Why a decision request did not get its answer.
#[derive(Debug, thiserror::Error)]
pub enum DecisionError {
    /// No broker answers on the socket.
    #[error(
        "the key-custody broker is not reachable at {}: {source}; it holds the decision keys \
         on a host whose NixOS configuration enables \
         services.agent-harbor.key-custody.approvalDecisions",
        socket.display()
    )]
    NoBroker {
        /// The socket.
        socket: PathBuf,
        /// What failed.
        source: std::io::Error,
    },
    /// The broker refused.
    #[error("{}", refusal_text(.0))]
    Refused(Refusal),
    /// The broker answered something this request cannot be answered with.
    #[error("the key-custody broker answered {0:?}")]
    Unexpected(Response),
}

fn refusal_text(refusal: &Refusal) -> String {
    let what = match refusal.code {
        RefusalCode::NoTpm => "no TPM: the broker cannot reach the TPM, or the TPM refused the key",
        RefusalCode::NoPolkitAgent => {
            "no polkit agent: no polkit authentication agent can ask you (a desktop session's, \
             or pkttyagent on this terminal)"
        }
        RefusalCode::NotConfirmed => "not confirmed: polkit did not authenticate you",
        RefusalCode::NoDecisionKey => "no decision key of that name on this machine",
        RefusalCode::DecisionKeyExists => "a decision key of that name exists on this machine",
        RefusalCode::NotPinned | RefusalCode::ExecutableDeleted | RefusalCode::ForeignCode => {
            "this program is not an Agent Harbor build the broker serves"
        }
        RefusalCode::WrongUser => "the broker serves another user",
        _ => "the key-custody broker refused",
    };
    format!("{what} ({}: {})", refusal.code, refusal.detail)
}

/// A client of the broker on `socket`.
#[derive(Debug, Clone)]
pub struct DecisionClient {
    socket: PathBuf,
}

impl DecisionClient {
    /// A client of the broker on `socket`.
    pub fn new(socket: &Path) -> Self {
        Self {
            socket: socket.to_path_buf(),
        }
    }

    fn ask(&self, request: &Request) -> Result<Response, DecisionError> {
        let no_broker = |source| DecisionError::NoBroker {
            socket: self.socket.clone(),
            source,
        };
        let mut client = Client::connect(&self.socket).map_err(no_broker)?;
        match client.request(request).map_err(no_broker)? {
            Response::Refused(refusal) => Err(DecisionError::Refused(refusal)),
            answer => Ok(answer),
        }
    }

    /// Create `name`'s decision key: its public half, uncompressed SEC1.
    pub fn create(&self, name: &str) -> Result<Vec<u8>, DecisionError> {
        match self.ask(&Request::DecisionCreate {
            name: name.to_string(),
        })? {
            Response::DecisionKey(key) => Ok(key),
            other => Err(DecisionError::Unexpected(other)),
        }
    }

    /// Sign `message` with `name`'s key once polkit has authenticated you:
    /// the 64-byte `r || s`.
    pub fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<Vec<u8>, DecisionError> {
        match self.ask(&Request::DecisionSign {
            name: name.to_string(),
            message: message.to_vec(),
            prompt: prompt.to_string(),
        })? {
            Response::Signature(signature) => Ok(signature),
            other => Err(DecisionError::Unexpected(other)),
        }
    }

    /// Delete `name`'s key.
    pub fn delete(&self, name: &str) -> Result<(), DecisionError> {
        match self.ask(&Request::DecisionDelete {
            name: name.to_string(),
        })? {
            Response::Done => Ok(()),
            other => Err(DecisionError::Unexpected(other)),
        }
    }
}
