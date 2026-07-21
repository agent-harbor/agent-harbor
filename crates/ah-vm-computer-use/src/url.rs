// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for the `vnc://user:pass@host:port` URL that Tart's
//! `--vnc-experimental` prints on stdout.

use crate::error::{Result, RfbError};

/// The default RFB port when the URL omits one (RFB display `:0`).
pub const DEFAULT_VNC_PORT: u16 = 5900;

/// A parsed VNC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VncUrl {
    /// Host or IP the VNC server listens on.
    pub host: String,
    /// TCP port (defaults to [`DEFAULT_VNC_PORT`] when the URL omits it).
    pub port: u16,
    /// Username, if the URL carried one (Virtualization.framework typically
    /// omits it and only sets a password).
    pub username: Option<String>,
    /// The VNC password (percent-decoded). `None` when the URL has no userinfo.
    pub password: Option<String>,
}

impl VncUrl {
    /// Parse a `vnc://[user][:password]@host[:port]` URL.
    pub fn parse(input: &str) -> Result<Self> {
        let parsed =
            url::Url::parse(input).map_err(|e| RfbError::Url(format!("{input:?}: {e}")))?;
        if parsed.scheme() != "vnc" {
            return Err(RfbError::Url(format!(
                "expected scheme `vnc`, got `{}`",
                parsed.scheme()
            )));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| RfbError::Url(format!("{input:?}: missing host")))?
            .to_string();
        let port = parsed.port().unwrap_or(DEFAULT_VNC_PORT);

        // `url` percent-decodes username/password on access.
        let username = match parsed.username() {
            "" => None,
            u => Some(percent_decode(u).map_err(|e| RfbError::Url(format!("username: {e}")))?),
        };
        let password = match parsed.password() {
            Some(p) => {
                Some(percent_decode(p).map_err(|e| RfbError::Url(format!("password: {e}")))?)
            }
            None => None,
        };

        Ok(VncUrl {
            host,
            port,
            username,
            password,
        })
    }

    /// `host:port`, ready for [`std::net::TcpStream::connect`].
    pub fn socket_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Percent-decode a userinfo component to a UTF-8 `String`.
fn percent_decode(s: &str) -> std::result::Result<String, std::str::Utf8Error> {
    let bytes = percent_decode_bytes(s);
    std::str::from_utf8(&bytes).map(str::to_string)
}

/// Minimal RFC-3986 percent-decoder (avoids pulling in `percent-encoding`).
fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let raw = s.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(hi), Some(lo)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2])) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_tart_url() {
        let u = VncUrl::parse("vnc://vnc:s3cr3t@127.0.0.1:5901").unwrap();
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 5901);
        assert_eq!(u.username.as_deref(), Some("vnc"));
        assert_eq!(u.password.as_deref(), Some("s3cr3t"));
        assert_eq!(u.socket_addr(), "127.0.0.1:5901");
    }

    #[test]
    fn password_only_userinfo() {
        // Virtualization.framework prints `vnc://:PASSWORD@host:port`.
        let u = VncUrl::parse("vnc://:abcdef@192.168.64.2:5900").unwrap();
        assert_eq!(u.host, "192.168.64.2");
        assert_eq!(u.port, 5900);
        assert_eq!(u.username, None);
        assert_eq!(u.password.as_deref(), Some("abcdef"));
    }

    #[test]
    fn default_port_when_omitted() {
        let u = VncUrl::parse("vnc://host.local").unwrap();
        assert_eq!(u.port, DEFAULT_VNC_PORT);
        assert_eq!(u.password, None);
    }

    #[test]
    fn percent_encoded_password() {
        let u = VncUrl::parse("vnc://:a%20b%21@h:1").unwrap();
        assert_eq!(u.password.as_deref(), Some("a b!"));
    }

    #[test]
    fn rejects_non_vnc_scheme() {
        assert!(VncUrl::parse("http://h:1").is_err());
    }
}
