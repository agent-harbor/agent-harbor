// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A suspended guest's memory, sealed at rest (Batch K2c-2 review,
//! `specs/Executor-Enrollment.md` §3.1.1, D2/D3).
//!
//! A suspended guest's memory holds everything its runner and its agent held:
//! the session bundle on the guest's tmpfs (the run's credentials, the SDK
//! token, the recording-upload token) and whatever secrets the agent kept in
//! memory. QEMU's migration stream of that memory therefore never reaches the
//! host's disk in plaintext: the QEMU/KVM provisioner (`super::qemu`) hands
//! QEMU one end of a pipe and seals what comes out of the other with a fresh
//! key that lives only in the host daemon's memory (`SealedWriter`), and on
//! resume opens it again into the pipe QEMU reads its incoming migration from
//! (`unseal`). The key is never written anywhere: once the daemon that
//! suspended the guest is gone, the sealed memory can only be discarded (the
//! guest is then cold-booted from its disk, see `super::qemu`).
//!
//! # Format
//!
//! ```text
//! MAGIC (8 B, "AHGMEM01") || STREAM_ID (16 B, random)
//! { FLAG (1 B: 0 = more, 1 = last) || LEN (4 B, big endian) || SEALED (LEN B) }*
//! ```
//!
//! Each record seals at most [`CHUNK_LEN`] bytes of the stream with
//! [`ah_vault_crypto::aead::seal`] (XChaCha20-Poly1305 with a fresh random
//! nonce and the key-commitment tag), its associated data binding the stream
//! id, the record's index and its flag. Reordering, dropping, duplicating or
//! splicing records from another stream fails to open; so does a stream that
//! ends before its `last` record, or that goes on after it.
//!
//! References:
//! - Online authenticated encryption (the chunked STREAM construction this
//!   follows): Hoang, Reyhanitabar, Rogaway, Vizár, "Online
//!   Authenticated-Encryption and its Nonce-Reuse Misuse-Resistance",
//!   CRYPTO 2015 <https://eprint.iacr.org/2015/189>

use std::io::{self, Read, Write};

use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::aead::{AeadAlg, open, seal};

/// The file's magic.
pub const MAGIC: &[u8; 8] = b"AHGMEM01";
/// How much plaintext one record seals.
pub const CHUNK_LEN: usize = 1024 * 1024;
/// The largest sealed record a reader accepts: a chunk plus the AEAD's
/// header and tag (generously bounded).
const MAX_RECORD_LEN: usize = CHUNK_LEN + 1024;
/// Associated-data domain separation.
const AAD_DOMAIN: &[u8] = b"ah/guest-memory/v1";

const FLAG_MORE: u8 = 0;
const FLAG_LAST: u8 = 1;

fn aad(stream_id: &[u8; 16], index: u64, flag: u8) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_DOMAIN.len() + 16 + 8 + 1);
    aad.extend_from_slice(AAD_DOMAIN);
    aad.extend_from_slice(stream_id);
    aad.extend_from_slice(&index.to_be_bytes());
    aad.push(flag);
    aad
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Seals everything written to it into `inner` (see the module
/// documentation). [`SealedWriter::finish`] must be called: a stream that is
/// dropped unfinished has no `last` record and never opens.
pub struct SealedWriter<W: Write> {
    inner: W,
    key: SymmetricKey,
    stream_id: [u8; 16],
    index: u64,
    buffer: Vec<u8>,
}

impl<W: Write> SealedWriter<W> {
    /// Start a sealed stream into `inner` under `key`.
    ///
    /// # Errors
    ///
    /// Writing the header failed.
    pub fn new(mut inner: W, key: &SymmetricKey) -> io::Result<Self> {
        let mut stream_id = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut stream_id);
        inner.write_all(MAGIC)?;
        inner.write_all(&stream_id)?;
        Ok(Self {
            inner,
            key: key.clone(),
            stream_id,
            index: 0,
            buffer: Vec::with_capacity(CHUNK_LEN),
        })
    }

    fn emit(&mut self, flag: u8) -> io::Result<()> {
        let sealed = seal(
            AeadAlg::XChaCha20Poly1305,
            &self.key,
            &self.buffer,
            &aad(&self.stream_id, self.index, flag),
        )
        .map_err(|error| io::Error::other(format!("sealing the guest's memory: {error}")))?;
        let len = u32::try_from(sealed.len()).map_err(|_| invalid("a sealed record too long"))?;
        self.inner.write_all(&[flag])?;
        self.inner.write_all(&len.to_be_bytes())?;
        self.inner.write_all(&sealed)?;
        self.buffer.clear();
        self.index = self.index.checked_add(1).ok_or_else(|| invalid("too many sealed records"))?;
        Ok(())
    }

    /// Seal what is buffered as the `last` record and answer `inner`.
    ///
    /// # Errors
    ///
    /// Sealing or writing failed.
    pub fn finish(mut self) -> io::Result<W> {
        self.emit(FLAG_LAST)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for SealedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let room = CHUNK_LEN - self.buffer.len();
        let taken = room.min(bytes.len());
        self.buffer.extend_from_slice(&bytes[..taken]);
        if self.buffer.len() == CHUNK_LEN {
            self.emit(FLAG_MORE)?;
        }
        Ok(taken)
    }

    /// Records are sealed whole; flushing passes through what is sealed.
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Read exactly `buffer.len()` bytes, or answer `false` at a clean end of
/// file before the first byte.
fn read_exact_or_eof(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(invalid("the sealed memory ends inside a record")),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Open a stream [`SealedWriter`] sealed under `key`, writing the plaintext
/// to `out` as each record opens. Answers how many plaintext bytes it wrote.
///
/// A stream that does not open whole (a wrong key, a damaged, reordered,
/// truncated or extended record) is an error; what was written to `out`
/// before the error must then be discarded (QEMU fails an incoming migration
/// whose stream ends early).
///
/// # Errors
///
/// Reading, opening or writing failed.
pub fn unseal(mut reader: impl Read, key: &SymmetricKey, mut out: impl Write) -> io::Result<u64> {
    let mut magic = [0u8; 8];
    if !read_exact_or_eof(&mut reader, &mut magic)? || &magic != MAGIC {
        return Err(invalid("not a sealed guest memory"));
    }
    let mut stream_id = [0u8; 16];
    if !read_exact_or_eof(&mut reader, &mut stream_id)? {
        return Err(invalid("the sealed memory has no stream id"));
    }
    let mut written = 0u64;
    let mut index = 0u64;
    loop {
        let mut head = [0u8; 5];
        if !read_exact_or_eof(&mut reader, &mut head)? {
            return Err(invalid("the sealed memory ends before its last record"));
        }
        let flag = head[0];
        if flag != FLAG_MORE && flag != FLAG_LAST {
            return Err(invalid("a sealed record with an unknown flag"));
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > MAX_RECORD_LEN {
            return Err(invalid(
                "a sealed record longer than any this format writes",
            ));
        }
        let mut sealed = vec![0u8; len];
        if !read_exact_or_eof(&mut reader, &mut sealed)? {
            return Err(invalid("the sealed memory ends inside a record"));
        }
        let plain = open(key, &sealed, &aad(&stream_id, index, flag))
            .map_err(|_| invalid("a sealed record does not open"))?;
        out.write_all(&plain)?;
        written += plain.len() as u64;
        index += 1;
        if flag == FLAG_LAST {
            let mut extra = [0u8; 1];
            if read_exact_or_eof(&mut reader, &mut extra)? {
                return Err(invalid("the sealed memory goes on after its last record"));
            }
            out.flush()?;
            return Ok(written);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal_all(plain: &[u8], key: &SymmetricKey) -> Vec<u8> {
        let mut writer = SealedWriter::new(Vec::new(), key).unwrap();
        // Uneven writes, as a pipe delivers them.
        for piece in plain.chunks(70_001) {
            writer.write_all(piece).unwrap();
        }
        writer.finish().unwrap()
    }

    fn plain_with_marker(len: usize, marker: &[u8]) -> Vec<u8> {
        let mut plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        // Across a chunk boundary, and inside one.
        plain[CHUNK_LEN - 5..CHUNK_LEN - 5 + marker.len()].copy_from_slice(marker);
        plain[17..17 + marker.len()].copy_from_slice(marker);
        plain
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// The memory round-trips, and a secret in it (a credential marker) is
    /// nowhere in the sealed bytes.
    #[test]
    fn sealed_memory_round_trips_and_hides_its_secrets() {
        let key = SymmetricKey::generate();
        let marker = b"AH-SEALED-MEMORY-MARKER-CREDENTIAL";
        for len in [
            0,
            1,
            CHUNK_LEN - 1,
            CHUNK_LEN,
            CHUNK_LEN + 1,
            3 * CHUNK_LEN + 12_345,
        ] {
            let plain = if len > CHUNK_LEN + 64 {
                plain_with_marker(len, marker)
            } else {
                vec![7u8; len]
            };
            let sealed = seal_all(&plain, &key);
            assert!(sealed.starts_with(MAGIC));
            if len > CHUNK_LEN + 64 {
                assert!(contains(&plain, marker));
                assert!(!contains(&sealed, marker), "the marker is sealed");
            }
            let mut out = Vec::new();
            assert_eq!(
                unseal(sealed.as_slice(), &key, &mut out).unwrap(),
                len as u64
            );
            assert_eq!(out, plain, "length {len}");
        }
    }

    /// Only the key it was sealed under opens it.
    #[test]
    fn sealed_memory_opens_only_with_its_key() {
        let sealed = seal_all(&[1u8; 4096], &SymmetricKey::generate());
        let error = unseal(sealed.as_slice(), &SymmetricKey::generate(), Vec::new()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    /// Truncated, extended, reordered or damaged streams do not open.
    #[test]
    fn a_damaged_sealed_memory_does_not_open() {
        let key = SymmetricKey::generate();
        let plain = vec![9u8; 2 * CHUNK_LEN + 10];
        let sealed = seal_all(&plain, &key);
        let header = MAGIC.len() + 16;
        let record = |at: usize| {
            let len = u32::from_be_bytes(sealed[at + 1..at + 5].try_into().unwrap()) as usize;
            at + 5 + len
        };
        let first_end = record(header);
        let second_end = record(first_end);

        // Without its last record (the cut falls on a record boundary).
        let cut = &sealed[..second_end];
        assert!(
            unseal(cut, &key, Vec::new()).is_err(),
            "truncated at a record"
        );
        // Cut inside a record.
        assert!(unseal(&sealed[..sealed.len() - 3], &key, Vec::new()).is_err());
        // Bytes after the last record.
        let mut extended = sealed.clone();
        extended.push(0);
        assert!(unseal(extended.as_slice(), &key, Vec::new()).is_err());
        // The first two records swapped.
        let mut swapped = sealed[..header].to_vec();
        swapped.extend_from_slice(&sealed[first_end..second_end]);
        swapped.extend_from_slice(&sealed[header..first_end]);
        swapped.extend_from_slice(&sealed[second_end..]);
        assert!(unseal(swapped.as_slice(), &key, Vec::new()).is_err());
        // A flipped bit in a record.
        let mut flipped = sealed.clone();
        flipped[header + 200] ^= 1;
        assert!(unseal(flipped.as_slice(), &key, Vec::new()).is_err());
        // The last record's flag cleared (a later record would be expected).
        let mut unflagged = sealed.clone();
        unflagged[second_end] = 0;
        assert!(unseal(unflagged.as_slice(), &key, Vec::new()).is_err());
        // A record of another stream under the same key.
        let other = seal_all(&plain, &key);
        let mut spliced = sealed[..first_end].to_vec();
        spliced.extend_from_slice(&other[first_end..]);
        assert!(unseal(spliced.as_slice(), &key, Vec::new()).is_err());
        // Not a sealed memory at all.
        assert!(unseal(&b"QEVM\0\0\0\x03"[..], &key, Vec::new()).is_err());
    }
}
