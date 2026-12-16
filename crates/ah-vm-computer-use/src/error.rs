// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error type shared by the RFB codec, the URL parser, and the client.

/// Result alias for the crate.
pub type Result<T> = std::result::Result<T, RfbError>;

/// Everything that can go wrong parsing/encoding RFB or connecting a VNC server.
#[derive(Debug, thiserror::Error)]
pub enum RfbError {
    /// Underlying transport / buffer I/O failed (short read, closed socket, …).
    #[error("rfb i/o error: {0}")]
    Io(#[from] std::io::Error),

    /// The server's ProtocolVersion string was not a recognized `RFB 003.xxx`.
    #[error("unexpected ProtocolVersion from server: {0:?}")]
    ProtocolVersion(String),

    /// The server advertised zero security types — the handshake carries a
    /// human-readable failure reason in this case.
    #[error("server refused connection during security handshake: {0}")]
    SecurityHandshakeFailed(String),

    /// None of the server's offered security types is supported by this client
    /// (we implement None(1), opt-in only, and VNC-Auth(2)).
    #[error("no mutually-supported security type; server offered {0:?}")]
    UnsupportedSecurity(Vec<u8>),

    /// The server offered only security type None (no authentication) and the
    /// caller did not opt in to unauthenticated sessions. An impostor listening
    /// on the expected port must not get a session the client trusts.
    #[error(
        "server offered only unauthenticated security type None; refusing \
         (opt in with allow_unauthenticated); server offered {0:?}"
    )]
    UnauthenticatedRefused(Vec<u8>),

    /// A server-supplied length or size exceeded this client's fixed cap; the
    /// client refuses before allocating or reading the payload.
    #[error("server-supplied {what} of {len} exceeds the limit of {max}")]
    LengthLimit {
        /// Which field carried the oversized value.
        what: &'static str,
        /// The value the server sent.
        len: u64,
        /// The cap it exceeded.
        max: u64,
    },

    /// The server asked for VNC authentication but no password was supplied.
    #[error("server requires VNC authentication but no password was provided")]
    PasswordRequired,

    /// `SecurityResult` was non-zero: authentication was rejected.
    #[error("VNC authentication failed: {0}")]
    AuthFailed(String),

    /// A `FramebufferUpdate` rectangle used an encoding this client does not
    /// decode. VM1 advertises Raw only, so this indicates a non-conforming
    /// server or a future encoding (ZRLE/Tight) that is intentionally deferred.
    #[error("unsupported framebuffer encoding on the wire: {0}")]
    UnsupportedEncoding(i32),

    /// A message was structurally malformed (bad type byte, impossible length…).
    #[error("malformed RFB message: {0}")]
    Malformed(String),

    /// The `vnc://…` URL could not be parsed into host/port/password.
    #[error("invalid vnc url: {0}")]
    Url(String),

    /// Launching `tart` or parsing its `--vnc-experimental` endpoint failed
    /// (macOS host helper only).
    #[error("tart vnc endpoint error: {0}")]
    Tart(String),

    /// The OCR backend failed, or none is available on this platform (VM3).
    #[error("ocr backend error: {0}")]
    Ocr(String),

    /// `click_text`/`find_text` (VM4) found no on-screen text matching the query.
    #[error("no on-screen text matched query {query:?}")]
    TextNotFound {
        /// The query that matched nothing.
        query: String,
    },

    /// `click_text` (VM4) with the `Unique` strategy found more than one match and
    /// refuses to guess which one to click (ambiguous → defined error, never a
    /// silent wrong click).
    #[error("query {query:?} matched {count} on-screen regions; refusing to click ambiguously")]
    AmbiguousText {
        /// The ambiguous query.
        query: String,
        /// How many regions matched.
        count: usize,
    },

    /// `wait_text` (VM4) polled screenshot+OCR until the timeout without the query
    /// ever appearing.
    #[error("timed out after {elapsed_ms} ms waiting for on-screen text {query:?}")]
    WaitTimeout {
        /// The query that never appeared.
        query: String,
        /// Total elapsed virtual/real time before giving up, in milliseconds.
        elapsed_ms: u128,
    },
}
