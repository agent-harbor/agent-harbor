// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credential itself: a value that cannot be printed, cannot be cloned, and
//! records every time it is lent out.
//!
//! # Why the lend counter is part of the type and not the test harness
//!
//! Census axis 6 needs the *effect* counted, not the check read: *"the fixture
//! must count the effect — assert **zero** on every refusal and **exactly one** on
//! each accepted call."* The effect the broker's ordering claim is about is
//! reading the credential, so the count lives next to the credential. A harness
//! that counted dials instead would be counting a later effect and would score a
//! broker that read the secret and then refused as clean.
//!
//! # Why `Debug` is redacted rather than derived
//!
//! `tracing::error!(?request)` on a struct holding a derived-`Debug` secret puts
//! the secret in the log, and the census's "each egress channel" stage lists logs
//! first. A redacted `Debug` makes that unrepresentable rather than a review item.

use std::cell::Cell;
use std::fmt;

/// The redaction every rendering of a secret produces.
pub const REDACTED: &str = "«redacted»";

/// A provider credential.
///
/// Not `Clone`, not `Copy`, no `Default`, no public field, and both `Debug` and
/// `Display` render [`REDACTED`]. The only way to obtain the bytes is
/// [`CredentialVault::lend`], which counts.
pub struct BrokerCredential {
    secret: String,
}

impl BrokerCredential {
    /// Wrap a secret. Deliberately takes ownership of a `String`: a `&str` would
    /// leave a second copy alive in the caller's frame, and the caller is the
    /// process whose memory this module is trying to keep the secret out of.
    pub fn new(secret: String) -> Self {
        Self { secret }
    }

    /// The length, which is the only thing about a secret that is safe to report.
    pub fn len(&self) -> usize {
        self.secret.len()
    }

    /// Whether the secret is empty. Present because clippy asks for it next to
    /// `len`, and because an empty credential is a configuration error worth
    /// naming rather than a value to inject.
    pub fn is_empty(&self) -> bool {
        self.secret.is_empty()
    }
}

impl fmt::Debug for BrokerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The length is disclosed; the bytes are not. Disclosing nothing at all
        // makes a mis-wired empty credential indistinguishable from a real one in
        // a diagnostic, which is its own defect.
        write!(
            f,
            "BrokerCredential({REDACTED}, {} bytes)",
            self.secret.len()
        )
    }
}

impl fmt::Display for BrokerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl Drop for BrokerCredential {
    /// Overwrite the bytes before the allocation is returned.
    ///
    /// This is best-effort — the compiler may keep a copy the language cannot see,
    /// and `String`'s buffer may have been reallocated — which is exactly why it is
    /// **not** what the isolation claim rests on. The claim rests on the OS
    /// refusing the agent's read of this process's memory at all; see
    /// [`crate::isolation`]. Zeroing is defence in depth over that, and stating
    /// which one is load-bearing is the point of this comment.
    fn drop(&mut self) {
        // SAFETY-free: write through the `String`'s own mutable bytes by replacing
        // the contents with the same number of NULs, then truncating. No `unsafe`,
        // and no dependence on an allocator detail.
        let len = self.secret.len();
        self.secret.clear();
        self.secret.extend(std::iter::repeat_n('\0', len));
        self.secret.clear();
    }
}

/// The broker's credential store, and the lend counter the ordering fixtures read.
///
/// One vault per session. `Cell` rather than an atomic because the vault is not
/// `Sync` on purpose: a credential shared across threads is a credential in more
/// stacks than one.
pub struct CredentialVault {
    credential: BrokerCredential,
    lends: Cell<usize>,
}

impl CredentialVault {
    /// Store a credential.
    pub fn new(credential: BrokerCredential) -> Self {
        Self {
            credential,
            lends: Cell::new(0),
        }
    }

    /// Store a secret given as text.
    pub fn with_secret(secret: impl Into<String>) -> Self {
        Self::new(BrokerCredential::new(secret.into()))
    }

    /// How many times the credential has been read.
    ///
    /// The number a refusal fixture asserts is **zero** and an accepted call
    /// asserts is **exactly one**. Both halves are required: zero-on-refusal is
    /// satisfied by a broker that never reads the credential at all.
    pub fn lend_count(&self) -> usize {
        self.lends.get()
    }

    /// Read the credential, counting the read.
    ///
    /// Crate-private: nothing outside the broker may take the bytes, and inside the
    /// broker the only caller is [`crate::egress::authorize`], which requires a
    /// [`crate::destination::ValidatedDestination`] to be called at all.
    pub(crate) fn lend(&self) -> &str {
        self.lends.set(self.lends.get() + 1);
        &self.credential.secret
    }

    /// The credential, for a length or a redacted rendering. Does **not** count as
    /// a lend: reading `len()` does not disclose the secret, and counting it would
    /// make the ordering fixtures fire on a diagnostic.
    pub fn credential(&self) -> &BrokerCredential {
        &self.credential
    }
}

impl fmt::Debug for CredentialVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialVault")
            .field("credential", &self.credential)
            .field("lends", &self.lends.get())
            .finish()
    }
}
