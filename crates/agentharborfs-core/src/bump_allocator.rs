// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bump-pointer allocator storage backend for kernel-assisted I/O.
//!
//! Writes content linearly (append-only) on a memory-mapped file or block device.
//! Each allocation advances the write pointer forward, aligned to `block_size`.
//! Old space is never reclaimed -- this is acceptable because AgentHarborFS preserves all
//! data (deleted files become part of history).
//!
//! The key feature is `get_physical_extent()`: given a ContentId, it returns the
//! physical (byte offset, length) on the backing device. This enables FSKit's
//! `blockmapFile()` to tell the kernel where file data lives, allowing the kernel
//! to perform I/O directly on the device without crossing user space.

use crate::error::{FsError, FsResult};
use crate::storage::StorageBackend;
use crate::types::{ContentId, FallocateMode};
use memmap2::MmapMut;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Mutex;

/// Physical extent on the backing device.
#[derive(Debug, Clone, Copy)]
pub struct PhysicalExtent {
    /// Byte offset from the start of the device/file.
    pub offset: u64,
    /// Allocated (physical) length in bytes (block-aligned).
    pub allocated: u64,
    /// Logical length in bytes (the actual data size, <= allocated).
    pub length: u64,
}

/// Bump-pointer allocator storage backend.
///
/// Content is written linearly into a memory-mapped backing file. The write
/// pointer only advances forward; space is never reclaimed. This simplicity
/// enables direct kernel I/O by exposing stable physical extents.
pub struct BumpAllocatorBackend {
    /// Path to the backing device or file (for reference/debugging).
    #[allow(dead_code)]
    device_path: PathBuf,
    /// Memory-mapped backing file.
    mmap: Mutex<MmapMut>,
    /// Current write position (only advances, never reclaims).
    write_offset: Mutex<u64>,
    /// ContentId -> physical extent mapping.
    allocations: Mutex<HashMap<ContentId, PhysicalExtent>>,
    /// Reference counts per ContentId.
    refcounts: Mutex<HashMap<ContentId, usize>>,
    /// Sealed content IDs.
    sealed: Mutex<HashSet<ContentId>>,
    /// Next ContentId counter.
    next_id: Mutex<u64>,
    /// Block size alignment (typically 4096 bytes).
    block_size: u64,
    /// Total capacity of the backing device in bytes.
    capacity: u64,
}

impl BumpAllocatorBackend {
    /// Open an existing file and memory-map it.
    ///
    /// The file must already exist and have non-zero size.
    pub fn new(device_path: PathBuf, block_size: u64) -> FsResult<Self> {
        assert!(block_size > 0 && block_size.is_power_of_two());

        let file = OpenOptions::new().read(true).write(true).open(&device_path)?;

        let capacity = file.metadata()?.len();
        if capacity == 0 {
            return Err(FsError::InvalidArgument);
        }

        let mmap = unsafe { MmapMut::map_mut(&file)? };

        Ok(Self {
            device_path,
            mmap: Mutex::new(mmap),
            write_offset: Mutex::new(0),
            allocations: Mutex::new(HashMap::new()),
            refcounts: Mutex::new(HashMap::new()),
            sealed: Mutex::new(HashSet::new()),
            next_id: Mutex::new(1),
            block_size,
            capacity,
        })
    }

    /// Create a backing file of the given capacity and memory-map it.
    ///
    /// If the file already exists it is truncated to `capacity`.
    pub fn from_size(device_path: PathBuf, capacity: u64, block_size: u64) -> FsResult<Self> {
        assert!(block_size > 0 && block_size.is_power_of_two());
        assert!(capacity > 0);

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&device_path)?;

        file.set_len(capacity)?;

        let mmap = unsafe { MmapMut::map_mut(&file)? };

        Ok(Self {
            device_path,
            mmap: Mutex::new(mmap),
            write_offset: Mutex::new(0),
            allocations: Mutex::new(HashMap::new()),
            refcounts: Mutex::new(HashMap::new()),
            sealed: Mutex::new(HashSet::new()),
            next_id: Mutex::new(1),
            block_size,
            capacity,
        })
    }

    /// Get the physical extent for a content ID.
    ///
    /// This is the key method for kernel-assisted I/O -- it tells FSKit
    /// where the file's bytes live on the device.
    pub fn get_physical_extent(&self, id: ContentId) -> Option<PhysicalExtent> {
        self.allocations.lock().unwrap().get(&id).copied()
    }

    /// Align a value up to the block_size boundary.
    fn align_up(&self, value: u64) -> u64 {
        (value + self.block_size - 1) & !(self.block_size - 1)
    }

    fn get_next_id(&self) -> ContentId {
        let mut next_id = self.next_id.lock().unwrap();
        let id = ContentId::new(*next_id);
        *next_id += 1;
        id
    }

    /// Reserve `size` bytes at the current write offset (block-aligned).
    /// Returns the offset where the reservation starts.
    fn reserve(&self, size: u64) -> FsResult<u64> {
        let aligned = self.align_up(size);
        let mut offset = self.write_offset.lock().unwrap();
        let start = *offset;
        let end = start.checked_add(aligned).ok_or(FsError::NoSpace)?;
        if end > self.capacity {
            return Err(FsError::NoSpace);
        }
        *offset = end;
        Ok(start)
    }
}

impl StorageBackend for BumpAllocatorBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn get_physical_extent(&self, id: ContentId) -> Option<(u64, u64)> {
        self.allocations
            .lock()
            .unwrap()
            .get(&id)
            .map(|extent| (extent.offset, extent.length))
    }

    fn allocate(&self, initial: &[u8]) -> FsResult<ContentId> {
        let id = self.get_next_id();

        if initial.is_empty() {
            // Zero-length allocation -- no physical space yet.
            let extent = PhysicalExtent {
                offset: 0,
                allocated: 0,
                length: 0,
            };
            self.allocations.lock().unwrap().insert(id, extent);
        } else {
            let data_len = initial.len() as u64;
            let phys_offset = self.reserve(data_len)?;
            let aligned = self.align_up(data_len);

            {
                let mut mmap = self.mmap.lock().unwrap();
                let start = phys_offset as usize;
                mmap[start..start + initial.len()].copy_from_slice(initial);
            }

            let extent = PhysicalExtent {
                offset: phys_offset,
                allocated: aligned,
                length: data_len,
            };
            self.allocations.lock().unwrap().insert(id, extent);
        }

        // Initialize refcount.
        self.refcounts.lock().unwrap().insert(id, 1);
        Ok(id)
    }

    fn read(&self, id: ContentId, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let allocations = self.allocations.lock().unwrap();
        let extent = allocations.get(&id).ok_or(FsError::NotFound)?;

        if offset >= extent.length {
            return Ok(0);
        }

        let available = (extent.length - offset) as usize;
        let to_read = std::cmp::min(buf.len(), available);

        let mmap = self.mmap.lock().unwrap();
        let start = (extent.offset + offset) as usize;
        buf[..to_read].copy_from_slice(&mmap[start..start + to_read]);
        Ok(to_read)
    }

    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize> {
        if data.is_empty() {
            return Ok(0);
        }

        let end_u64 = offset.checked_add(data.len() as u64).ok_or(FsError::InvalidArgument)?;

        let mut allocations = self.allocations.lock().unwrap();
        let extent = allocations.get_mut(&id).ok_or(FsError::NotFound)?;

        if extent.allocated == 0 {
            // First write -- allocate space.
            let needed = self.align_up(end_u64);
            let phys_offset = self.reserve(needed)?;

            let mut mmap = self.mmap.lock().unwrap();
            let start = phys_offset as usize + offset as usize;
            mmap[start..start + data.len()].copy_from_slice(data);

            extent.offset = phys_offset;
            extent.allocated = needed;
            extent.length = end_u64;
            return Ok(data.len());
        }

        if end_u64 <= extent.allocated {
            // Fits within current allocation.
            let mut mmap = self.mmap.lock().unwrap();
            let start = (extent.offset + offset) as usize;
            mmap[start..start + data.len()].copy_from_slice(data);
            if end_u64 > extent.length {
                extent.length = end_u64;
            }
            return Ok(data.len());
        }

        // Need larger allocation -- copy old data then write new data.
        let new_needed = self.align_up(end_u64);
        let new_offset = self.reserve(new_needed)?;

        let mut mmap = self.mmap.lock().unwrap();
        // Copy old data to new location.
        let old_start = extent.offset as usize;
        let old_len = extent.length as usize;
        // Use an intermediate buffer to avoid aliasing issues with mmap slice.
        let old_data: Vec<u8> = mmap[old_start..old_start + old_len].to_vec();
        let new_start = new_offset as usize;
        mmap[new_start..new_start + old_len].copy_from_slice(&old_data);

        // Write new data.
        let write_start = new_start + offset as usize;
        mmap[write_start..write_start + data.len()].copy_from_slice(data);

        extent.offset = new_offset;
        extent.allocated = new_needed;
        if end_u64 > extent.length {
            extent.length = end_u64;
        }

        Ok(data.len())
    }

    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()> {
        let mut allocations = self.allocations.lock().unwrap();
        let extent = allocations.get_mut(&id).ok_or(FsError::NotFound)?;

        if new_len <= extent.length {
            // Shrink: just update logical length, physical space is not reclaimed.
            extent.length = new_len;
            return Ok(());
        }

        // Grow: may need new allocation if new_len exceeds allocated space.
        if new_len <= extent.allocated {
            // Zero-fill the gap in the mmap.
            let mut mmap = self.mmap.lock().unwrap();
            let gap_start = (extent.offset + extent.length) as usize;
            let gap_end = (extent.offset + new_len) as usize;
            mmap[gap_start..gap_end].fill(0);
            extent.length = new_len;
            return Ok(());
        }

        // Need a larger allocation.
        let new_needed = self.align_up(new_len);
        let new_offset = self.reserve(new_needed)?;

        let mut mmap = self.mmap.lock().unwrap();
        // Copy old data.
        if extent.length > 0 {
            let old_start = extent.offset as usize;
            let old_len = extent.length as usize;
            let old_data: Vec<u8> = mmap[old_start..old_start + old_len].to_vec();
            let new_start = new_offset as usize;
            mmap[new_start..new_start + old_len].copy_from_slice(&old_data);
        }
        // Zero-fill the new region beyond old length.
        let zero_start = (new_offset + extent.length) as usize;
        let zero_end = (new_offset + new_len) as usize;
        mmap[zero_start..zero_end].fill(0);

        extent.offset = new_offset;
        extent.allocated = new_needed;
        extent.length = new_len;
        Ok(())
    }

    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId> {
        let allocations = self.allocations.lock().unwrap();
        let base_extent = *allocations.get(&base).ok_or(FsError::NotFound)?;
        drop(allocations);

        let new_id = self.get_next_id();

        if base_extent.length == 0 {
            let extent = PhysicalExtent {
                offset: 0,
                allocated: 0,
                length: 0,
            };
            self.allocations.lock().unwrap().insert(new_id, extent);
            self.refcounts.lock().unwrap().insert(new_id, 1);
            return Ok(new_id);
        }

        // Allocate new space and copy data.
        let new_needed = self.align_up(base_extent.length);
        let new_offset = self.reserve(new_needed)?;

        {
            let mut mmap = self.mmap.lock().unwrap();
            let old_start = base_extent.offset as usize;
            let old_len = base_extent.length as usize;
            let data: Vec<u8> = mmap[old_start..old_start + old_len].to_vec();
            let new_start = new_offset as usize;
            mmap[new_start..new_start + old_len].copy_from_slice(&data);
        }

        let new_extent = PhysicalExtent {
            offset: new_offset,
            allocated: new_needed,
            length: base_extent.length,
        };
        self.allocations.lock().unwrap().insert(new_id, new_extent);
        self.refcounts.lock().unwrap().insert(new_id, 1);
        Ok(new_id)
    }

    fn seal(&self, id: ContentId) -> FsResult<()> {
        let allocations = self.allocations.lock().unwrap();
        if !allocations.contains_key(&id) {
            return Err(FsError::NotFound);
        }
        drop(allocations);

        self.sealed.lock().unwrap().insert(id);
        Ok(())
    }

    fn sync(&self, _id: ContentId, _data_only: bool) -> FsResult<()> {
        // Flush the mmap to disk.
        let mmap = self.mmap.lock().unwrap();
        mmap.flush().map_err(FsError::Io)?;
        Ok(())
    }

    fn fallocate(&self, id: ContentId, mode: FallocateMode, offset: u64, len: u64) -> FsResult<()> {
        match mode {
            FallocateMode::Allocate => {
                let target = offset.checked_add(len).ok_or(FsError::InvalidArgument)?;
                let mut allocations = self.allocations.lock().unwrap();
                let extent = allocations.get_mut(&id).ok_or(FsError::NotFound)?;
                if target > extent.length {
                    drop(allocations);
                    self.truncate(id, target)?;
                }
                Ok(())
            }
            FallocateMode::PunchHole => {
                // Bump allocator cannot truly punch holes, but we can zero-fill.
                if len == 0 {
                    return Ok(());
                }
                let allocations = self.allocations.lock().unwrap();
                let extent = allocations.get(&id).ok_or(FsError::NotFound)?;
                let start = std::cmp::min(offset, extent.length);
                let end = std::cmp::min(offset.saturating_add(len), extent.length);
                if start < end {
                    let mut mmap = self.mmap.lock().unwrap();
                    let phys_start = (extent.offset + start) as usize;
                    let phys_end = (extent.offset + end) as usize;
                    mmap[phys_start..phys_end].fill(0);
                }
                Ok(())
            }
        }
    }

    fn copy_range(
        &self,
        src: ContentId,
        src_offset: u64,
        dst: ContentId,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        if len == 0 {
            return Ok(0);
        }

        // Read source data first.
        let allocations = self.allocations.lock().unwrap();
        let src_extent = *allocations.get(&src).ok_or(FsError::NotFound)?;
        drop(allocations);

        let start = std::cmp::min(src_offset, src_extent.length);
        if start >= src_extent.length {
            return Ok(0);
        }
        let available = (src_extent.length - start) as usize;
        let to_copy = std::cmp::min(len as usize, available);

        let buffer = {
            let mmap = self.mmap.lock().unwrap();
            let phys_start = (src_extent.offset + start) as usize;
            mmap[phys_start..phys_start + to_copy].to_vec()
        };

        // Write to destination (this handles reallocation if needed).
        let written = self.write(dst, dst_offset, &buffer)?;
        Ok(written as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn make_backend(capacity: u64, block_size: u64) -> BumpAllocatorBackend {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        // Keep the file alive by leaking the handle (test only).
        let _ = tmp.into_temp_path();
        BumpAllocatorBackend::from_size(path, capacity, block_size).unwrap()
    }

    #[test]
    fn test_bump_allocator_write_read() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"hello world").unwrap();

        let mut buf = [0u8; 11];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 11);
        assert_eq!(&buf, b"hello world");

        // Partial read.
        let mut buf = [0u8; 5];
        let n = backend.read(id, 6, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf, b"world");
    }

    #[test]
    fn test_bump_allocator_write_then_overwrite() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"").unwrap();

        // First write.
        let n = backend.write(id, 0, b"hello").unwrap();
        assert_eq!(n, 5);

        let mut buf = [0u8; 5];
        backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");

        // Overwrite within allocated space.
        backend.write(id, 0, b"HELLO").unwrap();
        backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"HELLO");
    }

    #[test]
    fn test_bump_allocator_sequential_offsets() {
        let backend = make_backend(1 << 20, 4096);

        let id1 = backend.allocate(b"aaaa").unwrap();
        let id2 = backend.allocate(b"bbbb").unwrap();
        let id3 = backend.allocate(b"cccccccc").unwrap();

        let e1 = backend.get_physical_extent(id1).unwrap();
        let e2 = backend.get_physical_extent(id2).unwrap();
        let e3 = backend.get_physical_extent(id3).unwrap();

        // Offsets should be sequential and block-aligned.
        assert_eq!(e1.offset, 0);
        assert_eq!(e1.allocated, 4096);
        assert_eq!(e2.offset, 4096);
        assert_eq!(e2.allocated, 4096);
        assert_eq!(e3.offset, 8192);
        assert_eq!(e3.allocated, 4096);

        // Logical lengths match data size.
        assert_eq!(e1.length, 4);
        assert_eq!(e2.length, 4);
        assert_eq!(e3.length, 8);
    }

    #[test]
    fn test_bump_allocator_get_physical_extent() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"test data here").unwrap();
        let extent = backend.get_physical_extent(id).unwrap();

        assert_eq!(extent.offset, 0);
        assert_eq!(extent.length, 14);
        assert_eq!(extent.allocated, 4096);

        // Verify the data at that offset.
        let mut buf = [0u8; 14];
        backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"test data here");
    }

    #[test]
    fn test_bump_allocator_clone_cow() {
        let backend = make_backend(1 << 20, 4096);

        let id1 = backend.allocate(b"original").unwrap();
        let id2 = backend.clone_cow(id1).unwrap();

        // Both should have same content.
        let mut buf1 = [0u8; 8];
        let mut buf2 = [0u8; 8];
        backend.read(id1, 0, &mut buf1).unwrap();
        backend.read(id2, 0, &mut buf2).unwrap();
        assert_eq!(&buf1, b"original");
        assert_eq!(&buf2, b"original");

        // They should be at different physical locations.
        let e1 = backend.get_physical_extent(id1).unwrap();
        let e2 = backend.get_physical_extent(id2).unwrap();
        assert_ne!(e1.offset, e2.offset);

        // Modifying clone should not affect original.
        backend.write(id2, 0, b"modified").unwrap();
        backend.read(id1, 0, &mut buf1).unwrap();
        backend.read(id2, 0, &mut buf2).unwrap();
        assert_eq!(&buf1, b"original");
        assert_eq!(&buf2, b"modified");
    }

    #[test]
    fn test_bump_allocator_truncate_shrink() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"hello world").unwrap();
        backend.truncate(id, 5).unwrap();

        let mut buf = [0u8; 11];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf[..5], b"hello");

        let extent = backend.get_physical_extent(id).unwrap();
        assert_eq!(extent.length, 5);
        // Physical allocation unchanged.
        assert_eq!(extent.allocated, 4096);
    }

    #[test]
    fn test_bump_allocator_truncate_grow() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"hi").unwrap();
        backend.truncate(id, 10).unwrap();

        let extent = backend.get_physical_extent(id).unwrap();
        assert_eq!(extent.length, 10);

        // Read back: first 2 bytes are "hi", rest are zero.
        let mut buf = [0xFFu8; 10];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 10);
        assert_eq!(&buf[..2], b"hi");
        assert_eq!(&buf[2..], &[0u8; 8]);
    }

    #[test]
    fn test_bump_allocator_seal() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"data").unwrap();
        assert!(!backend.sealed.lock().unwrap().contains(&id));

        backend.seal(id).unwrap();
        assert!(backend.sealed.lock().unwrap().contains(&id));
    }

    #[test]
    fn test_bump_allocator_seal_not_found() {
        let backend = make_backend(1 << 20, 4096);
        let result = backend.seal(ContentId::new(999));
        assert!(result.is_err());
    }

    #[test]
    fn test_bump_allocator_read_beyond_eof() {
        let backend = make_backend(1 << 20, 4096);
        let id = backend.allocate(b"short").unwrap();

        let mut buf = [0u8; 10];
        let n = backend.read(id, 100, &mut buf).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn test_bump_allocator_no_space() {
        // Small capacity: only 1 block.
        let backend = make_backend(4096, 4096);

        let _id1 = backend.allocate(b"fills block").unwrap();
        // Second allocation should fail.
        let result = backend.allocate(b"too much");
        assert!(result.is_err());
    }

    #[test]
    fn test_bump_allocator_write_extends_beyond_allocation() {
        let backend = make_backend(1 << 20, 4096);

        let id = backend.allocate(b"small").unwrap();
        let e1 = backend.get_physical_extent(id).unwrap();
        assert_eq!(e1.offset, 0);

        // Write data that exceeds the initial 4096-byte allocation.
        let big_data = vec![0x42u8; 5000];
        backend.write(id, 0, &big_data).unwrap();

        let e2 = backend.get_physical_extent(id).unwrap();
        // Should have been reallocated to a new offset.
        assert_ne!(e2.offset, e1.offset);
        assert!(e2.allocated >= 5000);
        assert_eq!(e2.length, 5000);

        // Verify data.
        let mut buf = vec![0u8; 5000];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 5000);
        assert!(buf.iter().all(|&b| b == 0x42));
    }

    #[test]
    fn test_bump_allocator_copy_range() {
        let backend = make_backend(1 << 20, 4096);

        let src = backend.allocate(b"source data here").unwrap();
        let dst = backend.allocate(b"").unwrap();

        let copied = backend.copy_range(src, 7, dst, 0, 9).unwrap();
        assert_eq!(copied, 9);

        let mut buf = [0u8; 9];
        backend.read(dst, 0, &mut buf).unwrap();
        assert_eq!(&buf, b"data here");
    }

    #[test]
    fn test_bump_allocator_from_existing_file() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_path_buf();
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&path).unwrap();
            f.set_len(1 << 20).unwrap();
            f.flush().unwrap();
        }

        let backend = BumpAllocatorBackend::new(path, 4096).unwrap();
        let id = backend.allocate(b"via new()").unwrap();

        let mut buf = [0u8; 9];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 9);
        assert_eq!(&buf, b"via new()");
    }
}
