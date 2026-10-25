// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authorization-Code + PKCE (RFC 7636) helpers for `ah login --browser`.
//!
//! **Status (M2): client-side only.** The platform's OAuth surface currently
//! ships the *device* grant (M2 Pass A: `/api/v1/auth/device/*`) but **not** an
//! Authorization-Code + PKCE loopback endpoint — its broader OAuth is
//! redirect/callback scaffolding (see the design's "Alignment note — new
//! platform endpoint required", which adds only the device grant). We therefore
//! implement the *client* primitives here (verifier/challenge generation,
//! loopback redirect URI) and unit-test them, but `ah login --browser` falls
//! back to the device flow at runtime until the platform endpoint exists. This
//! is the documented deviation called out in the task brief; no PKCE
//! integration test is claimed.
//!
//! Reference: RFC 7636 <https://www.rfc-editor.org/rfc/rfc7636>.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};

/// A PKCE code verifier + its derived S256 challenge (RFC 7636 §4).
#[derive(Debug, Clone)]
pub struct PkcePair {
    /// High-entropy random verifier (43–128 chars, URL-safe).
    pub verifier: String,
    /// `BASE64URL(SHA256(verifier))` — sent on the authorization request.
    pub challenge: String,
    /// Always `"S256"` (we never use the insecure `plain` method).
    pub method: &'static str,
}

impl PkcePair {
    /// Generate a fresh PKCE pair using 32 bytes of OS entropy (→ 43-char
    /// verifier after base64url-no-pad encoding, satisfying RFC 7636 §4.1).
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let verifier = URL_SAFE_NO_PAD.encode(raw);

        let digest = Sha256::digest(verifier.as_bytes());
        let challenge = URL_SAFE_NO_PAD.encode(digest);

        Self {
            verifier,
            challenge,
            method: "S256",
        }
    }
}

/// Whether `ah login --browser` can plausibly drive a local browser: a browser
/// is usable AND stdin is a TTY (design §"Local browser + PKCE": auto-selected
/// "when a browser and `$DISPLAY`/default-browser are detected and stdin is a
/// TTY; otherwise the CLI falls back to device flow").
///
/// An explicit opener override (`AH_LOGIN_BROWSER_CMD`, see
/// [`super::browser_flow`]) bypasses the TTY requirement: declaring a custom
/// opener means the caller has supplied the browser equivalent itself (this is
/// how headless automation and the M13 e2e drive the loopback flow).
pub fn browser_mode_usable(stdin_is_tty: bool) -> bool {
    if browser_opener_overridden() {
        return true;
    }
    stdin_is_tty && browser_present()
}

/// Best-effort detection of a usable browser/display on this host. We avoid a
/// hard dependency on any GUI library: on Linux a graphical session is implied
/// by `$DISPLAY`/`$WAYLAND_DISPLAY`; macOS/Windows always have a default
/// browser; headless boxes set neither and fall through to the device flow.
pub fn browser_present() -> bool {
    if browser_opener_overridden() {
        return true;
    }
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        return true;
    }
    // Linux / other unix: require a graphical session.
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Whether the caller supplied an explicit browser-opener command via
/// `AH_LOGIN_BROWSER_CMD` (a non-empty value).
fn browser_opener_overridden() -> bool {
    std::env::var_os(super::browser_flow::BROWSER_CMD_ENV)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn verifier_and_challenge_have_expected_shape() {
        let p = PkcePair::generate();
        // 32 bytes → 43 base64url-no-pad chars.
        assert_eq!(p.verifier.len(), 43);
        // SHA-256 digest → 32 bytes → 43 base64url-no-pad chars.
        assert_eq!(p.challenge.len(), 43);
        assert_eq!(p.method, "S256");
        // URL-safe alphabet only (no '+', '/', or '=').
        for c in p.verifier.chars().chain(p.challenge.chars()) {
            assert!(
                c.is_ascii_alphanumeric() || c == '-' || c == '_',
                "non-url-safe char {c}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn challenge_is_deterministic_s256_of_verifier() {
        let p = PkcePair::generate();
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(p.verifier.as_bytes()));
        assert_eq!(p.challenge, expected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn generate_is_unique() {
        let a = PkcePair::generate();
        let b = PkcePair::generate();
        assert_ne!(a.verifier, b.verifier);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn browser_mode_requires_tty() {
        // Regardless of host, no TTY ⇒ never browser mode.
        assert!(!browser_mode_usable(false));
    }
}
