// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client side of SCRAM-SHA-256 (RFC 5802 with the SHA-256 parameters of
//! RFC 7677), as PostgreSQL uses it
//! (<https://www.postgresql.org/docs/current/sasl-authentication.html>).
//!
//! The password never crosses the wire: the client proves knowledge of it
//! with an HMAC over the exchange, and the server proves it holds the
//! verifier with its own signature, which this client **checks**, so a
//! server that does not know the verifier cannot complete the exchange.
//! Channel binding (`SCRAM-SHA-256-PLUS`) is not offered; the gs2 header is
//! `n,,`. The password is used as given: SASLprep normalization is the
//! identity for ASCII passwords, and a password SASLprep would change is not
//! supported.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// The mechanism name.
pub const MECHANISM: &str = "SCRAM-SHA-256";

/// The highest iteration count accepted from a server, so a hostile one
/// cannot make the broker spin.
pub const MAX_ITERATIONS: u32 = 10_000_000;

/// Why an exchange failed. Messages never contain the password or a key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScramError {
    #[error("the server's SCRAM message is malformed: {0}")]
    Malformed(&'static str),
    #[error("the server's nonce does not extend the client's")]
    NonceMismatch,
    #[error("the server's iteration count is out of range")]
    Iterations,
    #[error("the server's signature does not verify")]
    ServerSignature,
    #[error("the server reported a SCRAM error")]
    ServerError,
}

/// An exchange in progress.
pub struct ScramClient {
    password: Zeroizing<Vec<u8>>,
    client_nonce: String,
    client_first_bare: String,
    /// Set after the client-final message: the expected server signature.
    expected_server_signature: Option<Zeroizing<Vec<u8>>>,
}

impl std::fmt::Debug for ScramClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScramClient(<redacted>)")
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // `new_from_slice` accepts keys of any length for HMAC.
    let mut mac = HmacSha256::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// `Hi(str, salt, i)` of RFC 5802 § 2.2 (PBKDF2 with HMAC-SHA-256 and one
/// output block).
fn hi(password: &[u8], salt: &[u8], iterations: u32) -> Zeroizing<Vec<u8>> {
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac(password, &block);
    let mut result = Zeroizing::new(u.clone());
    for _ in 1..iterations {
        u = hmac(password, &u);
        for (r, b) in result.iter_mut().zip(u.iter()) {
            *r ^= b;
        }
    }
    result
}

impl ScramClient {
    /// Start an exchange with a fresh random nonce. `username` is sent in
    /// the client-first message; PostgreSQL ignores it (it authenticates the
    /// startup packet's user), and libpq sends it empty.
    pub fn new(password: &[u8]) -> Result<Self, ScramError> {
        let mut raw = [0u8; 18];
        getrandom::fill(&mut raw).map_err(|_| ScramError::Malformed("no randomness"))?;
        let nonce = base64::engine::general_purpose::STANDARD.encode(raw);
        Ok(Self::with_nonce(password, "", &nonce))
    }

    /// Start an exchange with a given nonce (the RFC test vectors).
    pub fn with_nonce(password: &[u8], username: &str, nonce: &str) -> Self {
        let username = username.replace('=', "=3D").replace(',', "=2C");
        Self {
            password: Zeroizing::new(password.to_vec()),
            client_nonce: nonce.to_string(),
            client_first_bare: format!("n={username},r={nonce}"),
            expected_server_signature: None,
        }
    }

    /// The client-first message.
    pub fn client_first(&self) -> String {
        format!("n,,{}", self.client_first_bare)
    }

    /// Answer the server-first message with the client-final message.
    ///
    /// # Errors
    ///
    /// A malformed server message, a nonce that does not extend ours, or an
    /// iteration count outside `1..=MAX_ITERATIONS`.
    pub fn client_final(&mut self, server_first: &str) -> Result<String, ScramError> {
        let mut nonce = None;
        let mut salt = None;
        let mut iterations = None;
        for attribute in server_first.split(',') {
            match attribute.split_once('=') {
                Some(("r", value)) => nonce = Some(value),
                Some(("s", value)) => salt = Some(value),
                Some(("i", value)) => iterations = Some(value),
                Some(("m", _)) => return Err(ScramError::Malformed("mandatory extension")),
                _ => {}
            }
        }
        let nonce = nonce.ok_or(ScramError::Malformed("no nonce"))?;
        if !nonce.starts_with(&self.client_nonce) || nonce.len() <= self.client_nonce.len() {
            return Err(ScramError::NonceMismatch);
        }
        let salt = base64::engine::general_purpose::STANDARD
            .decode(salt.ok_or(ScramError::Malformed("no salt"))?)
            .map_err(|_| ScramError::Malformed("salt is not base64"))?;
        let iterations: u32 = iterations
            .ok_or(ScramError::Malformed("no iteration count"))?
            .parse()
            .map_err(|_| ScramError::Malformed("iteration count is not a number"))?;
        if iterations == 0 || iterations > MAX_ITERATIONS {
            return Err(ScramError::Iterations);
        }
        let salted = hi(&self.password, &salt, iterations);
        let client_key = Zeroizing::new(hmac(&salted, b"Client Key"));
        let stored_key = Zeroizing::new(Sha256::digest(&*client_key).to_vec());
        let without_proof = format!("c=biws,r={nonce}");
        let auth_message = format!("{},{server_first},{without_proof}", self.client_first_bare);
        let client_signature = hmac(&stored_key, auth_message.as_bytes());
        let proof: Vec<u8> =
            client_key.iter().zip(client_signature.iter()).map(|(k, s)| k ^ s).collect();
        let server_key = Zeroizing::new(hmac(&salted, b"Server Key"));
        self.expected_server_signature =
            Some(Zeroizing::new(hmac(&server_key, auth_message.as_bytes())));
        Ok(format!(
            "{without_proof},p={}",
            base64::engine::general_purpose::STANDARD.encode(proof)
        ))
    }

    /// Check the server-final message.
    ///
    /// # Errors
    ///
    /// A server error, a malformed message, or a signature that does not
    /// match (the server does not hold this password's verifier).
    pub fn verify_server_final(&self, server_final: &str) -> Result<(), ScramError> {
        if server_final.starts_with("e=") {
            return Err(ScramError::ServerError);
        }
        let signature = server_final
            .split(',')
            .find_map(|attribute| attribute.strip_prefix("v="))
            .ok_or(ScramError::Malformed("no server signature"))?;
        let signature = base64::engine::general_purpose::STANDARD
            .decode(signature)
            .map_err(|_| ScramError::Malformed("server signature is not base64"))?;
        let expected = self
            .expected_server_signature
            .as_ref()
            .ok_or(ScramError::Malformed("server-final before client-final"))?;
        // Constant-time comparison.
        let differs = signature.len() != expected.len()
            || signature.iter().zip(expected.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0;
        if differs {
            return Err(ScramError::ServerSignature);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7677 § 3: the SCRAM-SHA-256 example exchange.
    #[test]
    fn the_rfc_7677_exchange_verifies() {
        let mut client = ScramClient::with_nonce(b"pencil", "user", "rOprNGfwEbeRWgbNEkqO");
        assert_eq!(client.client_first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        assert_eq!(
            client.client_final(server_first).unwrap(),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        client
            .verify_server_final("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .unwrap();
        assert_eq!(
            client.verify_server_final("v=AAAATRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="),
            Err(ScramError::ServerSignature)
        );
    }

    #[test]
    fn a_hostile_server_first_message_is_refused() {
        let mut client = ScramClient::with_nonce(b"pencil", "", "abc");
        assert_eq!(
            client.client_final("r=xyz123,s=AAAA,i=4096"),
            Err(ScramError::NonceMismatch)
        );
        assert_eq!(
            client.client_final("r=abc,s=AAAA,i=4096"),
            Err(ScramError::NonceMismatch)
        );
        assert_eq!(
            client.client_final("r=abcd,s=AAAA,i=0"),
            Err(ScramError::Iterations)
        );
        assert_eq!(
            client.client_final("r=abcd,s=AAAA,i=4294967295"),
            Err(ScramError::Iterations)
        );
        assert!(client.client_final("r=abcd,i=4096").is_err());
        assert_eq!(
            client.verify_server_final("e=invalid-proof"),
            Err(ScramError::ServerError)
        );
        assert!(format!("{client:?}").contains("redacted"));
    }
}
