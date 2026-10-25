// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker's connection to the upstream PostgreSQL server: TLS when the
//! endpoint asks for it, the startup packet the **broker** composes, and the
//! authentication exchange with the credential.
//!
//! Supported upstream authentication: SCRAM-SHA-256 (preferred; the
//! password never crosses the wire and the server's signature is checked),
//! and MD5 or cleartext password only on a loopback or TLS connection, where
//! nobody on the path can capture them. Kerberos, GSSAPI, SSPI and
//! channel-binding SCRAM are refused. None of the session's own startup
//! parameters reach the upstream except a short list of display settings,
//! and for a read-only endpoint the broker sets
//! `default_transaction_read_only = on` in the startup packet and then asks
//! the server whether it took effect, refusing the session when it did not
//! (a role-level setting cannot override the startup packet, but the broker
//! checks rather than assumes).

use std::pin::Pin;
use std::sync::Arc;

use ah_config_types::data_sources::{EndpointSource, EndpointUpstream, UpstreamTlsMode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;

use super::scram::{MECHANISM, ScramClient};
use super::wire::{
    Message, WireError, cstr, encode_ssl_request, encode_startup, error_fields, read_message,
    write_all, write_message,
};
use crate::secret::Secret;

/// The upstream stream, plain or TLS.
pub trait UpstreamIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> UpstreamIo for T {}

/// A connected, authenticated upstream session.
pub struct Upstream {
    pub io: Pin<Box<dyn UpstreamIo>>,
    /// The `ParameterStatus` messages the server sent at startup, to relay.
    pub parameters: Vec<Message>,
}

/// Why the upstream session could not be opened. The message is safe to
/// show the agent: it never holds the credential.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UpstreamError(pub String);

impl From<WireError> for UpstreamError {
    fn from(error: WireError) -> Self {
        Self(format!("the upstream connection failed: {error}"))
    }
}

/// The largest message accepted from the upstream during startup.
const MAX_STARTUP_MESSAGE: usize = 64 * 1024;

/// The session parameters a client may choose: display settings only.
/// `client_encoding` is pinned to UTF-8 (the classifier reads UTF-8), and
/// `options`, `replication` and every other parameter are dropped.
pub const FORWARDED_PARAMETERS: &[&str] = &[
    "application_name",
    "DateStyle",
    "TimeZone",
    "IntervalStyle",
    "extra_float_digits",
];

/// Connect to `endpoint`'s upstream and authenticate with `secret`, passing
/// on the client's display settings from `client_params`.
pub async fn connect(
    endpoint: &EndpointSource,
    secret: &Secret,
    client_params: &[(String, String)],
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Upstream, UpstreamError> {
    let EndpointUpstream::Postgres {
        host,
        port,
        user,
        database,
    } = &endpoint.upstream
    else {
        return Err(UpstreamError(
            "the endpoint is not a postgres endpoint".into(),
        ));
    };
    let tcp = TcpStream::connect((host.as_str(), *port))
        .await
        .map_err(|error| UpstreamError(format!("the upstream is unreachable: {}", error.kind())))?;
    let _ = tcp.set_nodelay(true);
    let encrypted = endpoint.upstream_tls == UpstreamTlsMode::Verify;
    let mut io: Pin<Box<dyn UpstreamIo>> =
        if encrypted {
            let config = tls.ok_or_else(|| UpstreamError("no TLS configuration".into()))?;
            let mut tcp = tcp;
            write_all(&mut tcp, &encode_ssl_request()).await?;
            let mut answer = [0u8; 1];
            tcp.read_exact(&mut answer).await.map_err(|error| {
                UpstreamError(format!("the upstream refused TLS: {}", error.kind()))
            })?;
            if answer[0] != b'S' {
                return Err(UpstreamError(
                    "the upstream does not accept TLS, and the endpoint requires it".into(),
                ));
            }
            let name =
                crate::tls_client::server_name(host).map_err(|e| UpstreamError(e.to_string()))?;
            let stream =
                tokio_rustls::TlsConnector::from(config).connect(name, tcp).await.map_err(
                    |error| UpstreamError(format!("the upstream's TLS handshake failed: {error}")),
                )?;
            Box::pin(stream)
        } else {
            Box::pin(tcp)
        };
    // Cleartext and MD5 hand the password (or a replayable hash of it) to
    // whoever sees the connection; only a loopback or TLS upstream may ask.
    let password_may_cross = encrypted || endpoint.upstream.is_loopback();

    let mut params = vec![
        ("user".to_string(), user.clone()),
        ("database".to_string(), database.clone()),
        ("client_encoding".to_string(), "UTF8".to_string()),
        ("standard_conforming_strings".to_string(), "on".to_string()),
    ];
    if endpoint.read_only {
        params.push((
            "default_transaction_read_only".to_string(),
            "on".to_string(),
        ));
    }
    for (name, value) in client_params {
        if FORWARDED_PARAMETERS.contains(&name.as_str()) && !params.iter().any(|(n, _)| n == name) {
            params.push((name.clone(), value.clone()));
        }
    }
    write_all(&mut io, &encode_startup(&params)).await?;

    let password = secret.expose();
    let mut scram: Option<ScramClient> = None;
    let mut parameters = Vec::new();
    loop {
        let message = read_message(&mut io, MAX_STARTUP_MESSAGE).await?;
        match message.tag {
            b'R' => {
                if message.body.len() < 4 {
                    return Err(UpstreamError("a malformed authentication request".into()));
                }
                let code = i32::from_be_bytes([
                    message.body[0],
                    message.body[1],
                    message.body[2],
                    message.body[3],
                ]);
                let payload = &message.body[4..];
                match code {
                    0 => {}
                    3 => {
                        if !password_may_cross {
                            return Err(UpstreamError(
                                "the upstream asked for a cleartext password over an unencrypted \
                                 connection off this host; the broker does not send it (use \
                                 SCRAM-SHA-256 or TLS)"
                                    .into(),
                            ));
                        }
                        let mut body = password.to_vec();
                        body.push(0);
                        write_message(&mut io, &Message::new(b'p', body)).await?;
                    }
                    5 => {
                        if !password_may_cross {
                            return Err(UpstreamError(
                                "the upstream asked for MD5 authentication over an unencrypted \
                                 connection off this host; the broker does not answer it (use \
                                 SCRAM-SHA-256 or TLS)"
                                    .into(),
                            ));
                        }
                        let salt = payload
                            .get(..4)
                            .ok_or_else(|| UpstreamError("a malformed MD5 request".into()))?;
                        write_message(
                            &mut io,
                            &Message::new(b'p', md5_response(password, user, salt)),
                        )
                        .await?;
                    }
                    10 => {
                        let offered: Vec<&[u8]> =
                            payload.split(|b| *b == 0).filter(|m| !m.is_empty()).collect();
                        if !offered.contains(&MECHANISM.as_bytes()) {
                            return Err(UpstreamError(
                                "the upstream offers no SASL mechanism the broker supports".into(),
                            ));
                        }
                        let client = ScramClient::new(password)
                            .map_err(|error| UpstreamError(error.to_string()))?;
                        let first = client.client_first();
                        let mut body = MECHANISM.as_bytes().to_vec();
                        body.push(0);
                        body.extend_from_slice(&(first.len() as i32).to_be_bytes());
                        body.extend_from_slice(first.as_bytes());
                        write_message(&mut io, &Message::new(b'p', body)).await?;
                        scram = Some(client);
                    }
                    11 => {
                        let client = scram.as_mut().ok_or_else(|| {
                            UpstreamError("an unexpected SASL continuation".into())
                        })?;
                        let server_first = std::str::from_utf8(payload)
                            .map_err(|_| UpstreamError("a malformed SASL message".into()))?;
                        let final_message = client
                            .client_final(server_first)
                            .map_err(|error| UpstreamError(error.to_string()))?;
                        write_message(&mut io, &Message::new(b'p', final_message.into_bytes()))
                            .await?;
                    }
                    12 => {
                        let client = scram
                            .as_ref()
                            .ok_or_else(|| UpstreamError("an unexpected SASL completion".into()))?;
                        let server_final = std::str::from_utf8(payload)
                            .map_err(|_| UpstreamError("a malformed SASL message".into()))?;
                        client
                            .verify_server_final(server_final)
                            .map_err(|error| UpstreamError(error.to_string()))?;
                    }
                    other => {
                        return Err(UpstreamError(format!(
                            "the upstream asked for an authentication method the broker does not \
                             support ({other})"
                        )));
                    }
                }
            }
            b'S' => parameters.push(message),
            b'K' | b'N' => {}
            b'Z' => break,
            b'E' => {
                let (sqlstate, text) = error_fields(&message.body);
                return Err(UpstreamError(format!(
                    "the upstream refused the broker's session ({sqlstate}): {text}"
                )));
            }
            other => {
                return Err(UpstreamError(format!(
                    "an unexpected upstream message {:?} during startup",
                    char::from(other)
                )));
            }
        }
    }
    if endpoint.read_only {
        verify_read_only(&mut io).await?;
    }
    Ok(Upstream { io, parameters })
}

/// `md5` + md5(md5(password + user) + salt), in hex, NUL-terminated.
fn md5_response(password: &[u8], user: &str, salt: &[u8]) -> Vec<u8> {
    use md5::{Digest, Md5};
    let mut inner = Md5::new();
    inner.update(password);
    inner.update(user.as_bytes());
    let inner = hex::encode(inner.finalize());
    let mut outer = Md5::new();
    outer.update(inner.as_bytes());
    outer.update(salt);
    let mut body = format!("md5{}", hex::encode(outer.finalize())).into_bytes();
    body.push(0);
    body
}

/// Ask the server whether `default_transaction_read_only` is on, and refuse
/// the session when it is not.
async fn verify_read_only(io: &mut Pin<Box<dyn UpstreamIo>>) -> Result<(), UpstreamError> {
    write_message(
        io,
        &Message::new(b'Q', b"SHOW default_transaction_read_only\0".to_vec()),
    )
    .await?;
    let mut value: Option<String> = None;
    loop {
        let message = read_message(io, MAX_STARTUP_MESSAGE).await?;
        match message.tag {
            b'D' => {
                // One column: int16 count, int32 length, bytes.
                let body = &message.body;
                if body.len() >= 6 {
                    let len = i32::from_be_bytes([body[2], body[3], body[4], body[5]]);
                    if len >= 0 {
                        let end = 6 + len as usize;
                        if let Some(bytes) = body.get(6..end) {
                            value = Some(String::from_utf8_lossy(bytes).into_owned());
                        }
                    }
                }
            }
            b'T' | b'C' | b'N' | b'S' => {}
            b'E' => {
                let (sqlstate, _) = error_fields(&message.body);
                return Err(UpstreamError(format!(
                    "the upstream could not confirm the read-only guard ({sqlstate})"
                )));
            }
            b'Z' => break,
            _ => return Err(UpstreamError("an unexpected upstream message".into())),
        }
    }
    if value.as_deref() != Some("on") {
        return Err(UpstreamError(
            "the upstream session did not take default_transaction_read_only = on, so the broker \
             refused it"
                .into(),
        ));
    }
    Ok(())
}

/// The value of a `ParameterStatus` message, for tests and logs.
pub fn parameter_status(message: &Message) -> Option<(String, String)> {
    let (name, rest) = cstr(&message.body).ok()?;
    let (value, _) = cstr(rest).ok()?;
    Some((
        String::from_utf8_lossy(name).into_owned(),
        String::from_utf8_lossy(value).into_owned(),
    ))
}
