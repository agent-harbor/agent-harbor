// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal RivetKit engine ("/connect") BARE wire codec + userActor driver.
//!
//! Reconstructed first-hand from the amp SEA binary JS. The engine frames are
//! BARE-encoded (bare.org): tag byte + fields. Strings/data are varint(uint)
//! length-prefixed; u64 ids are LEB128 varint; bools are one byte; `args` /
//! `output` / `metadata` are BARE `data` fields (varint-len + raw bytes) whose
//! contents are an app-level encoding (CBOR). We only need empty/array outputs,
//! which we hand-encode.
//!
//! ToClient body union (tag):
//!   0 Init            { actorId:str, connectionId:str, connectionToken:str }
//!   1 Error           { group:str, code:str, message:str, metadata:opt<data>, actionId:opt<u64> }
//!   2 ActionResponse  { id:u64, output:data }
//!   3 Event           { name:str, args:data }
//! ToServer body union (tag):
//!   0 ActionRequest       { id:u64, name:str, args:data }
//!   1 SubscriptionRequest { eventName:str, subscribe:bool }

/// Encode an unsigned LEB128 varint (matches amp's IN/AW writer).
pub fn write_uvarint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

pub fn read_uvarint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result: u64 = 0;
    let mut shift = 0;
    loop {
        if *pos >= buf.len() || shift >= 64 {
            return None;
        }
        let byte = buf[*pos];
        *pos += 1;
        result |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    Some(result)
}

pub fn write_string(out: &mut Vec<u8>, s: &str) {
    write_uvarint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

pub fn write_data(out: &mut Vec<u8>, d: &[u8]) {
    write_uvarint(out, d.len() as u64);
    out.extend_from_slice(d);
}

pub fn read_string(buf: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_uvarint(buf, pos)? as usize;
    if *pos + len > buf.len() {
        return None;
    }
    let s = String::from_utf8_lossy(&buf[*pos..*pos + len]).to_string();
    *pos += len;
    Some(s)
}

pub fn read_data(buf: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    let len = read_uvarint(buf, pos)? as usize;
    if *pos + len > buf.len() {
        return None;
    }
    let d = buf[*pos..*pos + len].to_vec();
    *pos += len;
    Some(d)
}

// --- ToClient encoders ---
//
// Every engine frame is `serializeWithEmbeddedVersion`: a little-endian u16
// version prefix followed by the BARE body. The ToClient handler decodes
// versions 1..=4; the schema below is version 1 (Me$/ue$ in the binary).
const ENGINE_VERSION: u16 = 1;

fn framed(body: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + body.len());
    out.extend_from_slice(&ENGINE_VERSION.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

pub fn encode_init(actor_id: &str, connection_id: &str, connection_token: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(0u8); // tag Init
    write_string(&mut out, actor_id);
    write_string(&mut out, connection_id);
    write_string(&mut out, connection_token);
    framed(out)
}

pub fn encode_action_response(id: u64, output: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(2u8); // tag ActionResponse
    write_uvarint(&mut out, id);
    write_data(&mut out, output);
    framed(out)
}

#[allow(dead_code)]
pub fn encode_event(name: &str, args: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(3u8); // tag Event
    write_string(&mut out, name);
    write_data(&mut out, args);
    framed(out)
}

// --- ToServer decoder ---

#[derive(Debug)]
pub enum ToServer {
    ActionRequest {
        id: u64,
        name: String,
        args: Vec<u8>,
    },
    SubscriptionRequest {
        event_name: String,
        subscribe: bool,
    },
    Unknown(u8),
}

pub fn decode_to_server(buf: &[u8]) -> Option<ToServer> {
    // Strip the little-endian u16 embedded-version prefix.
    if buf.len() < 3 {
        return None;
    }
    let mut pos = 2usize;
    let tag = buf[pos];
    pos += 1;
    match tag {
        0 => {
            let id = read_uvarint(buf, &mut pos)?;
            let name = read_string(buf, &mut pos)?;
            let args = read_data(buf, &mut pos)?;
            Some(ToServer::ActionRequest { id, name, args })
        }
        1 => {
            let event_name = read_string(buf, &mut pos)?;
            let subscribe = *buf.get(pos)? != 0;
            Some(ToServer::SubscriptionRequest {
                event_name,
                subscribe,
            })
        }
        other => Some(ToServer::Unknown(other)),
    }
}

// --- Minimal CBOR encoders for action outputs ---

/// CBOR empty array `[]`  => 0x80
pub fn cbor_empty_array() -> Vec<u8> {
    vec![0x80]
}

/// CBOR null => 0xf6
#[allow(dead_code)]
pub fn cbor_null() -> Vec<u8> {
    vec![0xf6]
}

/// CBOR true/false
#[allow(dead_code)]
pub fn cbor_bool(b: bool) -> Vec<u8> {
    vec![if b { 0xf5 } else { 0xf4 }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        for v in [0u64, 1, 127, 128, 300, 16384, 1_000_000, u32::MAX as u64] {
            let mut out = Vec::new();
            write_uvarint(&mut out, v);
            let mut pos = 0;
            assert_eq!(read_uvarint(&out, &mut pos), Some(v));
            assert_eq!(pos, out.len());
        }
    }

    #[test]
    fn decode_action_request() {
        // build ActionRequest{id:5,name:"getRecentThreads",args:[]} with u16 version prefix
        let mut b = Vec::new();
        b.extend_from_slice(&1u16.to_le_bytes());
        b.push(0u8);
        write_uvarint(&mut b, 5);
        write_string(&mut b, "getRecentThreads");
        write_data(&mut b, &[0x80]);
        match decode_to_server(&b).unwrap() {
            ToServer::ActionRequest { id, name, .. } => {
                assert_eq!(id, 5);
                assert_eq!(name, "getRecentThreads");
            }
            other => panic!("wrong: {other:?}"),
        }
    }
}
