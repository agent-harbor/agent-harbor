// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A read-only reader of an LMDB data file (`data.mdb`), in pure Rust.
//!
//! Zed kept its agent threads in an LMDB environment,
//! `threads/threads-db.<n>.mdb/`, until it moved them to `threads.db`
//! (see [`super`]). Opening that environment with LMDB itself would write
//! its `lock.mdb` (reader table, even with `MDB_RDONLY`), and an
//! `MDB_NOLOCK` open still maps the file through a C library. Agent Harbor
//! only ever needs to walk the B+tree of one named database once, so this
//! module parses the file's pages directly: the file is opened read-only
//! and read with positioned reads; nothing is written, locked or created.
//!
//! The on-disk format is LMDB's (`libraries/liblmdb/mdb.c` of
//! <https://github.com/LMDB/lmdb>, branch `mdb.RE/0.9`; `heed`, the binding
//! Zed used, builds the `mdb.master` branch, whose data format is the same,
//! `MDB_DATA_VERSION` 1), for a 64-bit little-endian host:
//!
//! - Every page starts with a 16-byte header `MDB_page`: `mp_pgno: u64`,
//!   `mp_pad: u16`, `mp_flags: u16` (`P_BRANCH` 0x01, `P_LEAF` 0x02,
//!   `P_OVERFLOW` 0x04, `P_META` 0x08, `P_LEAF2` 0x20), then `mp_lower: u16`
//!   and `mp_upper: u16` (for an overflow page, `mp_pages: u32`, its page
//!   count). The node offsets `mp_ptrs[]: u16` follow the header, up to
//!   `mp_lower`.
//! - Pages 0 and 1 are meta pages: after the header, `MDB_meta` holds
//!   `mm_magic` (0xBEEFC0DE), `mm_version` (1), `mm_address`, `mm_mapsize`,
//!   `mm_dbs[2]` (the free-page database, whose `md_pad` is the page size,
//!   and the main database) and `mm_last_pg`, `mm_txnid`. The meta with
//!   the greater `mm_txnid` is the current one.
//! - A database record `MDB_db` is 48 bytes: `md_pad: u32`, `md_flags: u16`,
//!   `md_depth: u16`, then `md_branch_pages`, `md_leaf_pages`,
//!   `md_overflow_pages`, `md_entries` and `md_root` (`u64` each; `md_root`
//!   is `P_INVALID`, all ones, for an empty database).
//! - A node `MDB_node` is `mn_lo: u16`, `mn_hi: u16`, `mn_flags: u16`,
//!   `mn_ksize: u16`, then the key and, in a leaf, the data. A leaf node's
//!   data size is `mn_lo | mn_hi << 16`; with `F_BIGDATA` (0x01) its data is
//!   the `u64` number of the overflow page holding the value, which starts
//!   after that page's header. A branch node's child page number is
//!   `mn_lo | mn_hi << 16 | mn_flags << 32`.
//! - The main database's leaves hold the named databases: a node whose key
//!   is the name and whose `F_SUBDATA` (0x02) data is the `MDB_db` record.
//!
//! Duplicate-sorted databases (`F_DUPDATA`, `P_LEAF2`) are not read: Zed's
//! thread database is a plain key-value one. Every offset is bounds-checked
//! and the walk refuses cycles and depths beyond any real tree, so a damaged
//! file is an error, never a hang or a panic.

use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

/// `MDB_page`'s size: the offset of a page's node pointers.
const PAGE_HEADER: usize = 16;
/// `MDB_node`'s size before its key.
const NODE_HEADER: usize = 8;
/// `MDB_db`'s size.
const DB_RECORD: usize = 48;
/// `MDB_meta`'s magic number.
const MAGIC: u32 = 0xBEEF_C0DE;
/// The data format version this reader knows (`MDB_DATA_VERSION`).
const DATA_VERSION: u32 = 1;
/// `md_root` of an empty database.
const INVALID_PAGE: u64 = u64::MAX;

const P_BRANCH: u16 = 0x01;
const P_LEAF: u16 = 0x02;
const P_OVERFLOW: u16 = 0x04;
const P_LEAF2: u16 = 0x20;

const F_BIGDATA: u16 = 0x01;
const F_SUBDATA: u16 = 0x02;
const F_DUPDATA: u16 = 0x04;

/// No B+tree of a real file is this deep (LMDB's own cursor stack is 32).
const MAX_DEPTH: usize = 32;

/// What [`LmdbFile::walk`] hands each leaf node to: its key, flags and data.
type LeafVisitor<'a> = dyn FnMut(&[u8], u16, &[u8]) -> Result<(), LmdbError> + 'a;

/// Why an LMDB file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LmdbError {
    #[error("cannot read LMDB file {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is not an LMDB data file (no valid meta page)", .0.display())]
    NotLmdb(PathBuf),
    #[error("LMDB file {} is damaged: {detail}", .path.display())]
    Corrupt { path: PathBuf, detail: String },
    #[error("LMDB file {}: {detail} is not supported", .path.display())]
    Unsupported { path: PathBuf, detail: String },
}

impl LmdbError {
    /// A short class for reports, without the path.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Io { .. } => "io",
            Self::NotLmdb(_) => "not-lmdb",
            Self::Corrupt { .. } => "corrupt-lmdb",
            Self::Unsupported { .. } => "unsupported-lmdb",
        }
    }
}

/// A database record (`MDB_db`): where a database's tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LmdbDatabase {
    /// `md_flags`: how the database was created (`MDB_DUPSORT` 0x04, …).
    pub flags: u16,
    /// `md_entries`: how many entries the database records it holds.
    pub entries: u64,
    /// `md_root`: its root page, [`INVALID_PAGE`] when empty.
    root: u64,
}

/// Where one entry's value is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ValueLocation {
    /// In the leaf node itself.
    Inline(Vec<u8>),
    /// In the overflow pages starting at `page`.
    Overflow { page: u64, size: usize },
}

/// One key-value entry of a database, its value read on demand
/// ([`LmdbFile::value`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LmdbEntry {
    /// The key's bytes.
    pub key: Vec<u8>,
    value: ValueLocation,
}

impl LmdbEntry {
    /// The value's size in bytes.
    pub fn value_size(&self) -> usize {
        match &self.value {
            ValueLocation::Inline(bytes) => bytes.len(),
            ValueLocation::Overflow { size, .. } => *size,
        }
    }
}

/// An LMDB data file, opened read-only (see the module docs).
#[derive(Debug)]
pub struct LmdbFile {
    path: PathBuf,
    file: File,
    len: u64,
    page_size: usize,
    main: LmdbDatabase,
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

/// Parse an `MDB_db` record; the page size is the free database's `md_pad`.
fn database_record(bytes: &[u8]) -> Option<(LmdbDatabase, u32)> {
    if bytes.len() < DB_RECORD {
        return None;
    }
    Some((
        LmdbDatabase {
            flags: u16_at(bytes, 4)?,
            entries: u64_at(bytes, 32)?,
            root: u64_at(bytes, 40)?,
        },
        u32_at(bytes, 0)?,
    ))
}

/// A meta page's (page size, main database, transaction id), when valid.
fn meta(page: &[u8]) -> Option<(usize, LmdbDatabase, u64)> {
    let body = page.get(PAGE_HEADER..)?;
    if u32_at(body, 0)? != MAGIC || u32_at(body, 4)? != DATA_VERSION {
        return None;
    }
    // `mm_magic`, `mm_version`, `mm_address`, `mm_mapsize`: 24 bytes.
    let (_, page_size) = database_record(body.get(24..)?)?;
    let (main, _) = database_record(body.get(24 + DB_RECORD..)?)?;
    let txnid = u64_at(body, 24 + 2 * DB_RECORD + 8)?;
    let page_size = usize::try_from(page_size).ok()?;
    // LMDB's page size is the OS page size: a power of two, 4 KiB to 64 KiB.
    if !page_size.is_power_of_two() || !(512..=65536).contains(&page_size) {
        return None;
    }
    Some((page_size, main, txnid))
}

impl LmdbFile {
    /// Open the data file at `path` read-only and read its current meta
    /// page. The file is never written, and no lock file is opened.
    ///
    /// # Errors
    ///
    /// [`LmdbError`] when the file cannot be read or has no valid meta page.
    pub fn open(path: &Path) -> Result<Self, LmdbError> {
        let io = |source| LmdbError::Io {
            path: path.to_path_buf(),
            source,
        };
        // Opened as a session file (SEC-681): one regular file, not through
        // a symlink, and without blocking on a FIFO.
        let file = crate::session_watchers::open_session_file(path).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        let mut reader = Self {
            path: path.to_path_buf(),
            file,
            len,
            page_size: 0,
            main: LmdbDatabase {
                flags: 0,
                entries: 0,
                root: INVALID_PAGE,
            },
        };
        // The first meta page names the page size, which places the second.
        let header_len = PAGE_HEADER + 24 + 2 * DB_RECORD + 16;
        let first = reader.read_at(0, header_len.min(usize::try_from(len).unwrap_or(0)))?;
        let first = meta(&first);
        let page_size = first
            .map(|(size, _, _)| size)
            .ok_or_else(|| LmdbError::NotLmdb(path.to_path_buf()))?;
        let second = if len >= (2 * page_size) as u64 {
            reader.read_at(page_size as u64, header_len)?
        } else {
            Vec::new()
        };
        let second = meta(&second).filter(|(size, _, _)| *size == page_size);
        let current = [first, second]
            .into_iter()
            .flatten()
            .max_by_key(|(_, _, txnid)| *txnid)
            .ok_or_else(|| LmdbError::NotLmdb(path.to_path_buf()))?;
        reader.page_size = page_size;
        reader.main = current.1;
        Ok(reader)
    }

    fn corrupt(&self, detail: impl Into<String>) -> LmdbError {
        LmdbError::Corrupt {
            path: self.path.clone(),
            detail: detail.into(),
        }
    }

    /// `len` bytes at `offset`, which must lie within the file.
    fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, LmdbError> {
        let end = offset.checked_add(len as u64);
        if end.is_none_or(|end| end > self.len) {
            return Err(self.corrupt(format!(
                "a read of {len} bytes at {offset} ends past the file's {} bytes",
                self.len
            )));
        }
        let mut buffer = vec![0u8; len];
        read_exact_at(&self.file, &mut buffer, offset).map_err(|source| LmdbError::Io {
            path: self.path.clone(),
            source,
        })?;
        Ok(buffer)
    }

    /// Page `number`, whose header must name it.
    fn page(&self, number: u64) -> Result<Vec<u8>, LmdbError> {
        let offset = number
            .checked_mul(self.page_size as u64)
            .ok_or_else(|| self.corrupt(format!("page {number} is out of range")))?;
        let page = self.read_at(offset, self.page_size)?;
        if u64_at(&page, 0) != Some(number) {
            return Err(self.corrupt(format!("page {number} does not name itself")));
        }
        Ok(page)
    }

    /// The main database: its entries are the named databases.
    pub fn main_database(&self) -> LmdbDatabase {
        self.main
    }

    /// The named database `name` (`mdb_dbi_open(txn, name, 0)`), or `None`
    /// when the environment has none of that name.
    ///
    /// # Errors
    ///
    /// [`LmdbError`] when the main database cannot be read.
    pub fn named_database(&self, name: &str) -> Result<Option<LmdbDatabase>, LmdbError> {
        let mut found = None;
        self.walk(self.main, &mut |key, flags, data| {
            if key == name.as_bytes() && flags & F_SUBDATA != 0 {
                found = database_record(data).map(|(db, _)| db);
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Every entry of `database`, in key order, values not read yet.
    ///
    /// # Errors
    ///
    /// [`LmdbError`] when the tree is damaged or duplicate-sorted.
    pub fn entries(&self, database: LmdbDatabase) -> Result<Vec<LmdbEntry>, LmdbError> {
        let mut entries = Vec::new();
        self.walk(database, &mut |key, flags, data| {
            if flags & (F_DUPDATA | F_SUBDATA) != 0 {
                return Err(LmdbError::Unsupported {
                    path: PathBuf::new(),
                    detail: "a duplicate-sorted or nested database".to_string(),
                });
            }
            let value = if flags & F_BIGDATA != 0 {
                // `walk` hands an overflow node on as its page number and
                // its value's size.
                match (
                    u64_at(data, 0),
                    u64_at(data, 8).and_then(|size| usize::try_from(size).ok()),
                ) {
                    (Some(page), Some(size)) => ValueLocation::Overflow { page, size },
                    _ => {
                        return Err(LmdbError::Corrupt {
                            path: PathBuf::new(),
                            detail: "an overflow node without its page number".to_string(),
                        });
                    }
                }
            } else {
                ValueLocation::Inline(data.to_vec())
            };
            entries.push(LmdbEntry {
                key: key.to_vec(),
                value,
            });
            Ok(())
        })
        .map_err(|error| self.with_path(error))?;
        Ok(entries)
    }

    /// The value of `entry`.
    ///
    /// # Errors
    ///
    /// [`LmdbError`] when its overflow pages are damaged.
    pub fn value(&self, entry: &LmdbEntry) -> Result<Vec<u8>, LmdbError> {
        match &entry.value {
            ValueLocation::Inline(bytes) => Ok(bytes.clone()),
            ValueLocation::Overflow { page, size } => {
                let first = self.page(*page)?;
                let flags = u16_at(&first, 10).unwrap_or_default();
                if flags & P_OVERFLOW == 0 {
                    return Err(self.corrupt(format!("page {page} is no overflow page")));
                }
                let pages = u64::from(u32_at(&first, 12).unwrap_or_default());
                let room = (pages * self.page_size as u64).saturating_sub(PAGE_HEADER as u64);
                if (*size as u64) > room {
                    return Err(self.corrupt(format!(
                        "a value of {size} bytes does not fit its {pages} overflow pages"
                    )));
                }
                // `self.page` read the whole page, so this cannot overflow;
                // `read_at` checks that the value ends within the file
                // before it allocates.
                let offset = page * self.page_size as u64 + PAGE_HEADER as u64;
                self.read_at(offset, *size)
            }
        }
    }

    /// A walk error raised inside a callback carries no path; give it ours.
    fn with_path(&self, error: LmdbError) -> LmdbError {
        match error {
            LmdbError::Corrupt { path, detail } if path.as_os_str().is_empty() => {
                self.corrupt(detail)
            }
            LmdbError::Unsupported { path, detail } if path.as_os_str().is_empty() => {
                LmdbError::Unsupported {
                    path: self.path.clone(),
                    detail,
                }
            }
            other => other,
        }
    }

    /// Visit every leaf node of `database` in key order: its key, flags and
    /// data (for an `F_BIGDATA` node, the overflow page number followed by
    /// the value's size, 8 bytes each).
    fn walk(&self, database: LmdbDatabase, visit: &mut LeafVisitor<'_>) -> Result<(), LmdbError> {
        if database.root == INVALID_PAGE {
            return Ok(());
        }
        let mut seen = HashSet::new();
        self.walk_page(database.root, 0, &mut seen, visit)
    }

    fn walk_page(
        &self,
        number: u64,
        depth: usize,
        seen: &mut HashSet<u64>,
        visit: &mut LeafVisitor<'_>,
    ) -> Result<(), LmdbError> {
        if depth > MAX_DEPTH {
            return Err(self.corrupt("the tree is deeper than any real one"));
        }
        if !seen.insert(number) {
            return Err(self.corrupt(format!("page {number} is reached twice")));
        }
        let page = self.page(number)?;
        let flags = u16_at(&page, 10).unwrap_or_default();
        let lower = usize::from(u16_at(&page, 12).unwrap_or_default());
        if lower < PAGE_HEADER || lower > self.page_size || !(lower - PAGE_HEADER).is_multiple_of(2)
        {
            return Err(self.corrupt(format!("page {number} has a bad node count")));
        }
        if flags & P_LEAF2 != 0 {
            return Err(LmdbError::Unsupported {
                path: self.path.clone(),
                detail: format!("page {number} is a LEAF2 (duplicate-fixed) page"),
            });
        }
        let nodes = (lower - PAGE_HEADER) / 2;
        for index in 0..nodes {
            let offset = usize::from(u16_at(&page, PAGE_HEADER + 2 * index).unwrap_or_default());
            let node = page.get(offset..offset + NODE_HEADER).ok_or_else(|| {
                self.corrupt(format!("node {index} of page {number} is outside it"))
            })?;
            let lo = u64::from(u16_at(node, 0).unwrap_or_default());
            let hi = u64::from(u16_at(node, 2).unwrap_or_default());
            let node_flags = u16_at(node, 4).unwrap_or_default();
            let key_size = usize::from(u16_at(node, 6).unwrap_or_default());
            let key_start = offset + NODE_HEADER;
            let key = page.get(key_start..key_start + key_size).ok_or_else(|| {
                self.corrupt(format!(
                    "the key of node {index} of page {number} is outside it"
                ))
            })?;
            if flags & P_BRANCH != 0 {
                let child = lo | (hi << 16) | (u64::from(node_flags) << 32);
                self.walk_page(child, depth + 1, seen, visit)?;
            } else if flags & P_LEAF != 0 {
                let size = usize::try_from(lo | (hi << 16)).unwrap_or(usize::MAX);
                let data_start = key_start + key_size;
                if node_flags & F_BIGDATA != 0 {
                    let pointer = page.get(data_start..data_start + 8).ok_or_else(|| {
                        self.corrupt(format!("overflow node {index} of page {number} is cut"))
                    })?;
                    // The size travels with the page number: 8 bytes of page
                    // number, then 8 of size, read back by `entries`.
                    let mut data = pointer.to_vec();
                    data.extend_from_slice(&(size as u64).to_le_bytes());
                    visit(key, node_flags, &data)?;
                } else {
                    // `size` is up to 32 bits: saturating, so that no crafted
                    // size can overflow a 32-bit `usize`.
                    let data_end = data_start.saturating_add(size);
                    let data = page.get(data_start..data_end).ok_or_else(|| {
                        self.corrupt(format!(
                            "the data of node {index} of page {number} is outside it"
                        ))
                    })?;
                    visit(key, node_flags, data)?;
                }
            } else {
                return Err(self.corrupt(format!(
                    "page {number} is neither a branch nor a leaf (flags {flags:#x})"
                )));
            }
        }
        Ok(())
    }
}

/// Read exactly `buffer.len()` bytes at `offset` without moving a shared
/// cursor (so `&File` suffices).
#[cfg(unix)]
fn read_exact_at(file: &File, buffer: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt as _;
    while !buffer.is_empty() {
        let read = file.seek_read(buffer, offset)?;
        if read == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buffer = &mut buffer[read..];
        offset += read as u64;
    }
    Ok(())
}
