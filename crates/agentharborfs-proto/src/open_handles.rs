// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `handles.list { path_prefix }`: the open file handles of the server's
//! core that lie under a path
//! (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md` § Operations).
//!
//! The request has two replies, and which one a caller gets depends on who
//! the caller is, never on what it asks:
//!
//! - [`HandlesListResponse`], the detail (each handle's id, owner PID,
//!   modes and path), only for a daemon-scoped caller: an unbound
//!   connection to the interpose daemon. Owner PIDs and the paths of other
//!   processes' open files are not for every process that can reach a
//!   control channel.
//! - [`HandlesCountResponse`], counts only (how many handles, how many open
//!   for reading, for writing), for every other caller: the FSKit
//!   extension's control RPC and the FSKit host's control service, neither
//!   of which treats any caller as daemon-scoped.
//!   It names no file, handle or process.
//!
//! A handle's path is the path, within its branch, that it was opened by;
//! it is not updated when the file is later renamed or removed, so a file
//! removed while open still counts under the directory it was opened in.
//!
//! A detail reply lists handles only while its encoding stays within
//! [`HANDLES_LIST_REPLY_BUDGET`] bytes, and always gives the `total` number
//! of matching handles, which can exceed the number listed.

use ssz_derive::{Decode, Encode};

/// The most bytes the SSZ encoding of a detail reply
/// ([`crate::Response::HandlesList`], union selector included) may take, so
/// a core with many open handles still answers in one bounded message.
pub const HANDLES_LIST_REPLY_BUDGET: usize = 2048;

/// The longest `path_prefix` a server accepts, in bytes: macOS's `PATH_MAX`.
/// Every reply echoes the prefix, and a count reply must fit the FSKit
/// extension's 4096-byte control response buffer
/// (`AgentHarborFsVolume.swift`, `setXattr`) whatever the prefix.
pub const HANDLES_LIST_MAX_PREFIX_BYTES: usize = 1024;

/// `handles.list` request payload.
#[derive(Clone, Debug, PartialEq, Encode, Decode)]
pub struct HandlesListRequest {
    /// An absolute path (`/`-separated, UTF-8, at most
    /// [`HANDLES_LIST_MAX_PREFIX_BYTES`]). A handle counts when its path is
    /// this path or lies under it, compared component by component; `/`
    /// covers every open file handle. Each server resolves it in its own
    /// namespace, as it resolves any path (a mount's `/branches/<id>/…`
    /// names a path in that branch).
    pub path_prefix: Vec<u8>,
}

impl HandlesListRequest {
    /// The prefix, when it is one a server accepts: absolute, UTF-8 and at
    /// most [`HANDLES_LIST_MAX_PREFIX_BYTES`]. Otherwise the reason, for an
    /// `EINVAL` reply.
    pub fn absolute_prefix(&self) -> Result<&str, String> {
        if self.path_prefix.len() > HANDLES_LIST_MAX_PREFIX_BYTES {
            return Err(format!(
                "handles.list: path_prefix is longer than {HANDLES_LIST_MAX_PREFIX_BYTES} bytes"
            ));
        }
        match std::str::from_utf8(&self.path_prefix) {
            Ok(prefix) if prefix.starts_with('/') => Ok(prefix),
            _ => Err("handles.list: path_prefix must be an absolute UTF-8 path".to_string()),
        }
    }
}

/// One open file handle in a `handles.list` reply.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct OpenFileHandleEntry {
    /// The core's handle id.
    pub handle: u64,
    /// The core PID the handle was opened under.
    pub owner: u32,
    /// Opened for reading.
    pub read: bool,
    /// Opened for writing.
    pub write: bool,
    /// The path within its branch the handle was opened by.
    pub path: Vec<u8>,
}

/// `handles.list` detail reply, for a daemon-scoped caller only.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct HandlesListResponse {
    /// The request's prefix, echoed so a client can tell its reply from
    /// another request's.
    pub path_prefix: Vec<u8>,
    /// How many open file handles lie under the prefix.
    pub total: u64,
    /// The handles, in ascending handle id; fewer than `total` when the rest
    /// would not fit [`HANDLES_LIST_REPLY_BUDGET`].
    pub handles: Vec<OpenFileHandleEntry>,
}

/// `handles.list` count reply, for a caller that is not daemon-scoped. It
/// carries counts only: no handle id, owner or path.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct HandlesCountResponse {
    /// The request's prefix, echoed so a client can tell its reply from
    /// another request's.
    pub path_prefix: Vec<u8>,
    /// How many open file handles lie under the prefix.
    pub total: u64,
    /// How many of them are open for reading.
    pub read: u64,
    /// How many of them are open for writing.
    pub write: u64,
}

/// SSZ size of an [`OpenFileHandleEntry`] in a list, without its path: the
/// list's 4-byte offset to the entry, then the entry's fixed part (`handle`
/// 8, `owner` 4, `read` 1, `write` 1, the 4-byte offset of `path`).
const ENTRY_FIXED_BYTES: usize = 4 + 8 + 4 + 1 + 1 + 4;

/// SSZ size of a `handles.list` reply with no entries and an empty prefix:
/// the union selector (1), then the response's fixed part (the 4-byte offset
/// of `path_prefix`, `total` 8, the 4-byte offset of `handles`).
const REPLY_FIXED_BYTES: usize = 1 + 4 + 8 + 4;

impl OpenFileHandleEntry {
    /// The bytes this entry adds to a reply's encoding.
    fn encoded_len(&self) -> usize {
        ENTRY_FIXED_BYTES + self.path.len()
    }
}

impl HandlesListResponse {
    /// The reply for `path_prefix` whose matching handles are `matching`, in
    /// ascending handle id: every one of them counts in `total`, and they
    /// are listed in order while the reply's encoding stays within
    /// [`HANDLES_LIST_REPLY_BUDGET`].
    pub fn within_budget(
        path_prefix: Vec<u8>,
        matching: impl IntoIterator<Item = OpenFileHandleEntry>,
    ) -> Self {
        let mut size = REPLY_FIXED_BYTES + path_prefix.len();
        let mut total = 0u64;
        let mut handles = Vec::new();
        let mut listing = true;
        for entry in matching {
            total += 1;
            if listing {
                let grown = size + entry.encoded_len();
                if grown <= HANDLES_LIST_REPLY_BUDGET {
                    size = grown;
                    handles.push(entry);
                } else {
                    // Keep the listed handles a prefix of the ascending
                    // order: a later, shorter path is not listed either.
                    listing = false;
                }
            }
        }
        Self {
            path_prefix,
            total,
            handles,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Response;
    use ssz::{Decode, Encode};

    fn entry(handle: u64, path: &str) -> OpenFileHandleEntry {
        OpenFileHandleEntry {
            handle,
            owner: 7,
            read: true,
            write: handle.is_multiple_of(2),
            path: path.as_bytes().to_vec(),
        }
    }

    /// The size the builder accounts is the size the encoder produces, so
    /// the budget is a real bound on the bytes a server writes.
    #[test]
    fn accounted_size_is_the_encoded_size() {
        for count in [0usize, 1, 2, 5] {
            let entries: Vec<_> =
                (0..count).map(|i| entry(i as u64 + 1, &format!("/case/file-{i}"))).collect();
            let reply = HandlesListResponse::within_budget(b"/case".to_vec(), entries);
            let accounted = REPLY_FIXED_BYTES
                + reply.path_prefix.len()
                + reply.handles.iter().map(OpenFileHandleEntry::encoded_len).sum::<usize>();
            let encoded = Response::HandlesList(reply).as_ssz_bytes();
            assert_eq!(encoded.len(), accounted, "{count} entries");
        }
    }

    #[test]
    fn a_reply_that_would_exceed_the_budget_lists_a_prefix_and_counts_all() {
        let long = format!("/case/{}", "x".repeat(400));
        let entries: Vec<_> = (1..=20).map(|i| entry(i, &long)).collect();
        let reply = HandlesListResponse::within_budget(b"/case".to_vec(), entries.clone());
        assert_eq!(reply.total, 20);
        assert!(!reply.handles.is_empty() && reply.handles.len() < 20);
        assert_eq!(reply.handles[..], entries[..reply.handles.len()]);
        let encoded = Response::HandlesList(reply.clone()).as_ssz_bytes();
        assert!(
            encoded.len() <= HANDLES_LIST_REPLY_BUDGET,
            "{}",
            encoded.len()
        );
        assert_eq!(
            Response::from_ssz_bytes(&encoded).unwrap(),
            Response::HandlesList(reply)
        );
    }

    #[test]
    fn a_later_short_entry_is_not_listed_after_one_that_did_not_fit() {
        let entries = vec![
            entry(1, "/a"),
            entry(2, &format!("/{}", "y".repeat(HANDLES_LIST_REPLY_BUDGET))),
            entry(3, "/b"),
        ];
        let reply = HandlesListResponse::within_budget(b"/".to_vec(), entries);
        assert_eq!(reply.total, 3);
        assert_eq!(reply.handles, vec![entry(1, "/a")]);
    }

    /// A count reply, whatever prefix a server accepts, fits the FSKit
    /// extension's 4096-byte control response buffer with its 4-byte frame.
    #[test]
    fn a_count_reply_with_the_longest_prefix_fits_the_extension_buffer() {
        let reply = HandlesCountResponse {
            path_prefix: vec![b'p'; HANDLES_LIST_MAX_PREFIX_BYTES],
            total: u64::MAX,
            read: u64::MAX,
            write: u64::MAX,
        };
        let encoded = Response::HandlesCount(reply.clone()).as_ssz_bytes();
        assert!(4 + encoded.len() <= 4096, "{} bytes", encoded.len());
        assert_eq!(
            Response::from_ssz_bytes(&encoded).unwrap(),
            Response::HandlesCount(reply)
        );
    }

    #[test]
    fn a_prefix_is_accepted_only_absolute_utf8_and_within_the_limit() {
        let request = |bytes: Vec<u8>| HandlesListRequest { path_prefix: bytes };
        assert_eq!(request(b"/".to_vec()).absolute_prefix(), Ok("/"));
        assert_eq!(request(b"/a/b".to_vec()).absolute_prefix(), Ok("/a/b"));
        let longest = format!("/{}", "p".repeat(HANDLES_LIST_MAX_PREFIX_BYTES - 1));
        assert_eq!(
            request(longest.clone().into_bytes()).absolute_prefix(),
            Ok(longest.as_str())
        );
        for refused in [
            Vec::new(),
            b"a/b".to_vec(),
            vec![b'/', 0xff],
            format!("{longest}q").into_bytes(),
        ] {
            assert!(
                request(refused.clone()).absolute_prefix().is_err(),
                "{refused:?}"
            );
        }
    }
}
