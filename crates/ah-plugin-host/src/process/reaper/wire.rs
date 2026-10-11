// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch plan the owner hands its reaper over the control socket, right
//! after the reaper's hello: a little-endian, length-prefixed encoding of what
//! the root executes. Descriptors are not part of it: the reaper inherits them
//! at fixed numbers (see the parent module's `FD_*` constants).

use std::fmt;

use super::{FileIdentity, PROTOCOL};

/// Version of this encoding (checked by the reaper): the owner/reaper
/// protocol version itself, never a number of its own. The hello carries
/// [`PROTOCOL`] and the owner refuses a reaper of another one before it sends
/// a plan, so a change to this encoding — which must bump [`PROTOCOL`] — is
/// always reported as a reaper of another protocol version (a persistent
/// condition), never as a malformed plan (a passing one).
pub(super) const VERSION: u32 = PROTOCOL.unsigned_abs();
/// The largest plan a reaper accepts (the environment dominates its size).
pub(super) const MAX_PLAN: usize = 64 << 20;

/// What the root executes and how it is contained. Its `Debug` output shows
/// the environment's keys, never its values (they may carry
/// owner-constructed configuration), as every public plan type does.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Launch {
    pub(super) identity: FileIdentity,
    /// The image starts with `#!` (it is executed by path).
    pub(super) script: bool,
    /// The executable's real path (also `argv[0]`).
    pub(super) path: Vec<u8>,
    /// The full argument vector.
    pub(super) argv: Vec<Vec<u8>>,
    /// `KEY=value` entries: the whole environment.
    pub(super) envp: Vec<Vec<u8>>,
    pub(super) cwd: Vec<u8>,
    /// `RLIMIT_DATA` (Linux).
    pub(super) data_limit: Option<u64>,
    /// The generation's cgroup directory (Linux): the root joins it through
    /// the inherited `cgroup.procs` descriptor, and the reaper kills and
    /// removes it.
    pub(super) cgroup: Option<Vec<u8>>,
}

impl fmt::Debug for Launch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let env_keys: Vec<String> = self
            .envp
            .iter()
            .map(|entry| text(entry.split(|byte| *byte == b'=').next().unwrap_or_default()))
            .collect();
        f.debug_struct("Launch")
            .field("identity", &self.identity)
            .field("script", &self.script)
            .field("path", &text(&self.path))
            .field(
                "argv",
                &self.argv.iter().map(|arg| text(arg)).collect::<Vec<_>>(),
            )
            .field("env_keys", &env_keys)
            .field("cwd", &text(&self.cwd))
            .field("data_limit", &self.data_limit)
            .field("cgroup", &self.cgroup.as_deref().map(text))
            .finish()
    }
}

impl Launch {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_u32(&mut out, VERSION);
        let identity = &self.identity;
        put_u64(&mut out, identity.dev);
        put_u64(&mut out, identity.ino);
        put_i64(&mut out, identity.size);
        put_i64(&mut out, identity.mtime.0);
        put_i64(&mut out, identity.mtime.1);
        put_i64(&mut out, identity.ctime.0);
        put_i64(&mut out, identity.ctime.1);
        out.push(u8::from(self.script));
        put_bytes(&mut out, &self.path);
        put_list(&mut out, &self.argv);
        put_list(&mut out, &self.envp);
        put_bytes(&mut out, &self.cwd);
        match self.data_limit {
            Some(limit) => {
                out.push(1);
                put_u64(&mut out, limit);
            }
            None => out.push(0),
        }
        match &self.cgroup {
            Some(dir) => {
                out.push(1);
                put_bytes(&mut out, dir);
            }
            None => out.push(0),
        }
        out
    }

    /// The plan, or `None` if `bytes` is not exactly one well-formed plan of
    /// this version.
    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Input(bytes);
        if input.u32()? != VERSION {
            return None;
        }
        let identity = FileIdentity {
            dev: input.u64()?,
            ino: input.u64()?,
            size: input.i64()?,
            mtime: (input.i64()?, input.i64()?),
            ctime: (input.i64()?, input.i64()?),
        };
        let script = input.flag()?;
        let path = input.bytes()?;
        let argv = input.list()?;
        let envp = input.list()?;
        let cwd = input.bytes()?;
        let data_limit = if input.flag()? {
            Some(input.u64()?)
        } else {
            None
        };
        let cgroup = if input.flag()? {
            Some(input.bytes()?)
        } else {
            None
        };
        input.0.is_empty().then_some(Self {
            identity,
            script,
            path,
            argv,
            envp,
            cwd,
            data_limit,
            cgroup,
        })
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, u32::try_from(bytes.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(bytes);
}

fn put_list(out: &mut Vec<u8>, items: &[Vec<u8>]) {
    put_u32(out, u32::try_from(items.len()).unwrap_or(u32::MAX));
    for item in items {
        put_bytes(out, item);
    }
}

/// The unread rest of an encoded plan.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }

    fn flag(&mut self) -> Option<bool> {
        match self.take::<1>()? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }

    fn bytes(&mut self) -> Option<Vec<u8>> {
        let length = usize::try_from(self.u32()?).ok()?;
        if length > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(length);
        self.0 = rest;
        Some(head.to_vec())
    }

    fn list(&mut self) -> Option<Vec<Vec<u8>>> {
        let count = usize::try_from(self.u32()?).ok()?;
        // Every item takes at least its 4-byte length: a count beyond that is
        // malformed (and must not drive an allocation).
        if count > self.0.len() / 4 {
            return None;
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(self.bytes()?);
        }
        Some(items)
    }
}
