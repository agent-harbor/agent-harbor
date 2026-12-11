// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-vault-crypto
//!
//! Pure, **I/O-free** cryptographic foundation for the Agent Harbor end-to-end
//! encrypted credential vault (milestone M0 of *Platform Login and Credential
//! Sync*). This crate implements only primitives — no files, no network, no
//! global state — so it can be unit- and property-tested in isolation and reused
//! by the higher vault, sync, and CLI layers.
//!
//! ## What it provides
//!
//! - [`aead`] — a **key-committing** AEAD layer (XChaCha20-Poly1305 default,
//!   AES-256-GCM alternate) that defends against invisible-salamander /
//!   key-substitution attacks via an explicit HKDF-SHA-256 commitment tag.
//! - [`envelope`] — envelope encryption: per-secret DEKs, seal/open a secret
//!   under its DEK, wrap/unwrap a DEK under a KEK (UMK or Team Key), and the
//!   format-2 vault object functions that bind each object to its vault id,
//!   object id, version and tombstone flag, with the migration from format 1.
//! - [`binding`] — the canonical associated data of a format-2 vault object.
//! - [`wrap`] — X25519 sealed-box-style recipient wrapping of keys/DEKs.
//! - [`sign`] — Ed25519 provenance signatures over
//!   `(secret-id, version, ciphertext, timestamp)`, plus the domain-separated
//!   Extra publish and chat history bundle signatures.
//! - [`kdf`] — Argon2id Two-Secret Key Derivation producing the Root Unlock Key,
//!   with all Argon2id parameters serialized for forward cost-raising.
//! - [`hkdf_util`] — HKDF-SHA-256 with mandatory domain-separation labels.
//! - [`shamir`] — Shamir Secret Sharing (GF(256)) for recovery keys.
//! - [`key`] — a 256-bit symmetric key type that zeroizes on drop.
//!
//! All secret-bearing types zeroize their material on drop (`zeroize`).
//!
//! ## Design references
//! See `specs/Platform-Login-and-Credential-Sync.md` ("Cryptographic
//! Architecture") for the threat model and rationale, and the per-module docs
//! for the relevant RFCs / libsodium / academic references.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod aead;
pub mod binding;
pub mod envelope;
pub mod error;
pub mod hkdf_util;
pub mod kdf;
pub mod key;
pub mod sign;
pub mod vault_format;
pub mod wrap;

pub use error::{CryptoError, Result};
pub use key::{KEY_LEN, SymmetricKey};

pub mod shamir;
