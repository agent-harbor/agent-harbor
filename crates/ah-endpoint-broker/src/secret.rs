// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The upstream credential, held in memory the broker zeroes on drop and
//! never formats.

use zeroize::Zeroizing;

/// The credential a broker presents upstream: a database password, an API
/// token, or a PEM client certificate with its private key.
///
/// `Debug` prints a placeholder, there is no `Display`, and the bytes are
/// zeroed when the last clone is dropped, so a secret cannot reach a log line
/// by accident.
#[derive(Clone)]
pub struct Secret(std::sync::Arc<Zeroizing<Vec<u8>>>);

impl Secret {
    /// Wrap secret bytes.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(std::sync::Arc::new(Zeroizing::new(bytes)))
    }

    /// The secret's bytes, for the one place that presents them upstream.
    pub fn expose(&self) -> &[u8] {
        self.0.as_slice()
    }

    /// The secret as UTF-8 text, when it is.
    pub fn expose_str(&self) -> Option<&str> {
        std::str::from_utf8(self.expose()).ok()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_formats() {
        let secret = Secret::new(b"hunter2-fixture".to_vec());
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(secret.expose_str(), Some("hunter2-fixture"));
    }
}
