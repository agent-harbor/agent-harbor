// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The frame a control message travels in over the FSKit xattr transport:
//! a 4-byte little-endian length, then the message's SSZ bytes
//! (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Transports by
//! Platform, "macOS (FSKit)"). A client sets the framed request as the
//! `user.afs.rpc` extended attribute of the mount and reads the framed
//! response back from it.

use crate::{Request, Response};
use ssz::{Decode, Encode};

/// `request` in its frame.
pub fn frame_request(request: &Request) -> Vec<u8> {
    let payload = request.as_ssz_bytes();
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    framed.extend_from_slice(&payload);
    framed
}

/// The response in `framed`. An error says what is wrong with the frame or
/// the message; trailing bytes after the framed message are an error too.
pub fn unframe_response(framed: &[u8]) -> Result<Response, String> {
    let Some((len, payload)) = framed.split_first_chunk::<4>() else {
        return Err(format!(
            "a framed response needs a 4-byte length; got {} bytes",
            framed.len()
        ));
    };
    let len = u32::from_le_bytes(*len) as usize;
    if payload.len() != len {
        return Err(format!(
            "the frame announces {len} bytes but carries {}",
            payload.len()
        ));
    }
    Response::from_ssz_bytes(payload).map_err(|e| format!("decoding the response: {e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_response(response: &Response) -> Vec<u8> {
        let payload = response.as_ssz_bytes();
        let mut framed = (payload.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&payload);
        framed
    }

    #[test]
    fn a_request_frame_is_its_length_then_its_bytes() {
        let request = Request::handles_list("/case".to_string());
        let framed = frame_request(&request);
        let payload = request.as_ssz_bytes();
        assert_eq!(framed[..4], (payload.len() as u32).to_le_bytes());
        assert_eq!(framed[4..], payload[..]);
    }

    #[test]
    fn a_response_round_trips_through_its_frame() {
        let response = Response::error("x".to_string(), Some(5));
        assert_eq!(
            unframe_response(&frame_response(&response)).unwrap(),
            response
        );
    }

    #[test]
    fn a_short_or_mismatched_frame_is_an_error() {
        let framed = frame_response(&Response::error("x".to_string(), Some(5)));
        assert!(unframe_response(&framed[..3]).is_err());
        assert!(unframe_response(&framed[..framed.len() - 1]).is_err());
        let mut longer = framed.clone();
        longer.push(0);
        assert!(unframe_response(&longer).is_err());
    }
}
