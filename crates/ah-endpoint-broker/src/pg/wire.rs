// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Framing of the PostgreSQL frontend/backend protocol v3
//! (<https://www.postgresql.org/docs/current/protocol-message-formats.html>).
//!
//! Every message after the startup packet is a type byte, a big-endian
//! `int32` length that counts itself, and a body. The startup packet,
//! `SSLRequest`, `GSSENCRequest` and `CancelRequest` have no type byte.
//! Lengths are checked against a limit before anything is allocated, so a
//! peer cannot make the broker reserve gigabytes with one header.

use bytes::{BufMut, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Protocol version 3.0 in a startup packet.
pub const PROTOCOL_V3: i32 = 196_608;
/// The `SSLRequest` code.
pub const SSL_REQUEST: i32 = 80_877_103;
/// The `GSSENCRequest` code.
pub const GSSENC_REQUEST: i32 = 80_877_104;
/// The `CancelRequest` code.
pub const CANCEL_REQUEST: i32 = 80_877_102;

/// The largest startup packet accepted.
pub const MAX_STARTUP_LEN: usize = 10_000;

/// One typed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub tag: u8,
    pub body: Vec<u8>,
}

impl Message {
    pub fn new(tag: u8, body: Vec<u8>) -> Self {
        Self { tag, body }
    }

    /// The encoded message.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.body.len() + 5);
        out.push(self.tag);
        out.extend_from_slice(&((self.body.len() + 4) as i32).to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// The encoded length (type byte included).
    pub fn wire_len(&self) -> usize {
        self.body.len() + 5
    }
}

/// A protocol violation or an I/O failure.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("connection closed")]
    Closed,
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(String),
}

/// Read one typed message whose body is at most `max_body` bytes.
pub async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_body: usize,
) -> Result<Message, WireError> {
    let mut header = [0u8; 5];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(WireError::Closed);
        }
        Err(error) => return Err(error.into()),
    }
    let length = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if length < 4 {
        return Err(WireError::Protocol(format!(
            "invalid message length {length}"
        )));
    }
    let body_len = (length - 4) as usize;
    if body_len > max_body {
        return Err(WireError::Protocol(format!(
            "a {}-byte message exceeds the broker's limit of {max_body}",
            body_len
        )));
    }
    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body).await?;
    Ok(Message {
        tag: header[0],
        body,
    })
}

/// Read the header of the next typed message: its tag and body length.
pub async fn read_header<R: AsyncRead + Unpin>(reader: &mut R) -> Result<(u8, usize), WireError> {
    let mut header = [0u8; 5];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(WireError::Closed);
        }
        Err(error) => return Err(error.into()),
    }
    let length = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    if length < 4 {
        return Err(WireError::Protocol(format!(
            "invalid message length {length}"
        )));
    }
    Ok((header[0], (length - 4) as usize))
}

/// Read an untyped startup-phase packet: its code and body.
pub async fn read_startup<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(i32, Vec<u8>), WireError> {
    let mut header = [0u8; 8];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(WireError::Closed);
        }
        Err(error) => return Err(error.into()),
    }
    let length = i32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let code = i32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    if !(8..=MAX_STARTUP_LEN as i32).contains(&length) {
        return Err(WireError::Protocol(format!(
            "invalid startup packet length {length}"
        )));
    }
    let mut body = vec![0u8; length as usize - 8];
    reader.read_exact(&mut body).await?;
    Ok((code, body))
}

/// A startup packet's parameters (`name\0value\0…\0`).
pub fn parse_startup_params(body: &[u8]) -> Result<Vec<(String, String)>, WireError> {
    let mut params = Vec::new();
    let mut fields = body.split(|b| *b == 0);
    loop {
        let Some(name) = fields.next() else {
            return Err(WireError::Protocol(
                "unterminated startup parameters".into(),
            ));
        };
        if name.is_empty() {
            break;
        }
        let Some(value) = fields.next() else {
            return Err(WireError::Protocol(
                "a startup parameter without a value".into(),
            ));
        };
        let name = String::from_utf8(name.to_vec())
            .map_err(|_| WireError::Protocol("a startup parameter is not UTF-8".into()))?;
        let value = String::from_utf8(value.to_vec())
            .map_err(|_| WireError::Protocol("a startup parameter is not UTF-8".into()))?;
        params.push((name, value));
    }
    Ok(params)
}

/// Encode a startup packet for protocol 3.0.
pub fn encode_startup(params: &[(String, String)]) -> Vec<u8> {
    let mut body = BytesMut::new();
    body.put_i32(PROTOCOL_V3);
    for (name, value) in params {
        body.put_slice(name.as_bytes());
        body.put_u8(0);
        body.put_slice(value.as_bytes());
        body.put_u8(0);
    }
    body.put_u8(0);
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// The `SSLRequest` packet.
pub fn encode_ssl_request() -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(&8i32.to_be_bytes());
    out.extend_from_slice(&SSL_REQUEST.to_be_bytes());
    out
}

/// A NUL-terminated string at the start of `body`, and the rest.
pub fn cstr(body: &[u8]) -> Result<(&[u8], &[u8]), WireError> {
    let end = body
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| WireError::Protocol("an unterminated string".into()))?;
    Ok((&body[..end], &body[end + 1..]))
}

/// An `ErrorResponse` (or, with `fatal`, a `FATAL` one) with a SQLSTATE and
/// a message.
pub fn error_response(fatal: bool, sqlstate: &str, message: &str) -> Message {
    let severity = if fatal { "FATAL" } else { "ERROR" };
    let mut body = Vec::new();
    for (code, value) in [
        (b'S', severity),
        (b'V', severity),
        (b'C', sqlstate),
        (b'M', message),
    ] {
        body.push(code);
        body.extend_from_slice(value.as_bytes());
        body.push(0);
    }
    body.push(0);
    Message::new(b'E', body)
}

/// A `ReadyForQuery` with a transaction status (`I`, `T` or `E`).
pub fn ready_for_query(status: u8) -> Message {
    Message::new(b'Z', vec![status])
}

/// An `Authentication` message of `code` with `extra` payload.
pub fn authentication(code: i32, extra: &[u8]) -> Message {
    let mut body = code.to_be_bytes().to_vec();
    body.extend_from_slice(extra);
    Message::new(b'R', body)
}

/// Write raw bytes and flush.
pub async fn write_all<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<(), WireError> {
    writer.write_all(bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Write one message and flush.
pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
) -> Result<(), WireError> {
    write_all(writer, &message.encode()).await
}

/// The SQLSTATE, severity and message of an `ErrorResponse` body, for logs.
pub fn error_fields(body: &[u8]) -> (String, String) {
    let mut sqlstate = String::new();
    let mut message = String::new();
    let mut rest = body;
    while let Some((&code, tail)) = rest.split_first() {
        if code == 0 {
            break;
        }
        let Ok((value, after)) = cstr(tail) else {
            break;
        };
        let value = String::from_utf8_lossy(value).into_owned();
        match code {
            b'C' => sqlstate = value,
            b'M' => message = value,
            _ => {}
        }
        rest = after;
    }
    (sqlstate, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_round_trip_and_oversized_ones_are_refused() {
        let message = Message::new(b'Q', b"SELECT 1\0".to_vec());
        let encoded = message.encode();
        let mut reader = encoded.as_slice();
        assert_eq!(read_message(&mut reader, 64).await.unwrap(), message);
        let mut reader = encoded.as_slice();
        assert!(matches!(
            read_message(&mut reader, 4).await,
            Err(WireError::Protocol(_))
        ));
        let bad = [b'Q', 0, 0, 0, 2];
        assert!(matches!(
            read_message(&mut bad.as_slice(), 64).await,
            Err(WireError::Protocol(_))
        ));
    }

    #[test]
    fn startup_parameters_round_trip() {
        let params = vec![
            ("user".to_string(), "ro".to_string()),
            ("database".into(), "app".into()),
        ];
        let encoded = encode_startup(&params);
        assert_eq!(parse_startup_params(&encoded[8..]).unwrap(), params);
        assert!(parse_startup_params(b"user\0").is_err());
        let error = error_response(false, "42501", "refused");
        assert_eq!(
            error_fields(&error.body),
            ("42501".to_string(), "refused".to_string())
        );
    }
}
