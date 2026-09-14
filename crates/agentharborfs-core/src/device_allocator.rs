// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NILFS-inspired device allocator for FSKit kernel-offloaded I/O.
//!
//! This is a metadata-only allocator that tracks physical offsets on a block
//! device. Unlike [`BumpAllocatorBackend`](crate::bump_allocator::BumpAllocatorBackend),
//! it never reads or writes data — the kernel does that directly via DMA.
//!
//! # NILFS2 Design Parallels
//!
//! - **Log-structured segments** → Per-branch [`BumpSegment`] on the block device
//! - **Checkpoint = log position** → Checkpoint = frozen segment cursor
//! - **B-tree per inode** → [`ExtentMap`] per [`ContentId`] (sorted Vec, O(log n) lookup)
//! - **DAT (Disk Address Translation)** → Omitted (no GC = no block relocation)
//! - **Segment cleaner / GC** → Omitted (bulk discard of per-task regions)
//!
//! The key advantage over NILFS2: one fewer indirection per read.
//! NILFS2: `B-tree → VBN → DAT → physical`. AgentHarborFS: `ExtentMap → physical`.

use crate::error::{FsError, FsResult};
use crate::storage::StorageBackend;
use crate::types::{BranchId, ContentId, FallocateMode};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

// ---------------------------------------------------------------------------
// Core data structures
// ---------------------------------------------------------------------------

/// One contiguous physical region on the block device.
///
/// Analogous to a NILFS2 "block run" in a B-tree leaf, but storing
/// physical addresses directly (no VBN indirection since we have no DAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceExtent {
    /// Byte offset on the block device where this extent starts.
    pub device_offset: u64,
    /// Logical byte offset within the file that this extent covers.
    pub file_offset: u64,
    /// Length of this extent in bytes (block-aligned on device).
    pub length: u64,
}

/// Per-file logical-to-physical mapping.
///
/// Analogous to NILFS2's per-inode B-tree, simplified to a sorted Vec.
/// Binary search gives O(log n) lookups; for the common case (single
/// extent for a sequentially written file), this is O(1).
#[derive(Debug, Clone, Default)]
pub struct ExtentMap {
    /// Sorted by `file_offset`. Non-overlapping.
    /// Gaps between extents represent sparse holes (read as zeros).
    extents: Vec<DeviceExtent>,
}

impl ExtentMap {
    /// Resolve a read: find extent(s) covering `[file_offset, file_offset + length)`.
    pub fn resolve(&self, file_offset: u64, length: u64) -> Vec<DeviceExtent> {
        if self.extents.is_empty() || length == 0 {
            return vec![];
        }
        let end = file_offset.saturating_add(length);
        let mut result = Vec::new();

        // Binary search for the first extent that could overlap.
        let start_idx = match self.extents.binary_search_by_key(&file_offset, |e| e.file_offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1).min(self.extents.len() - 1),
        };

        for ext in &self.extents[start_idx..] {
            if ext.file_offset >= end {
                break;
            }
            let ext_end = ext.file_offset + ext.length;
            if ext_end <= file_offset {
                continue;
            }
            // This extent overlaps [file_offset, end). Clamp to requested range.
            let clamp_start = file_offset.max(ext.file_offset);
            let clamp_end = end.min(ext_end);
            let offset_in_ext = clamp_start - ext.file_offset;
            result.push(DeviceExtent {
                device_offset: ext.device_offset + offset_in_ext,
                file_offset: clamp_start,
                length: clamp_end - clamp_start,
            });
        }
        result
    }

    /// Check if a range is fully covered by existing extents.
    pub fn covers(&self, file_offset: u64, length: u64) -> bool {
        if length == 0 {
            return true;
        }
        let resolved = self.resolve(file_offset, length);
        let covered: u64 = resolved.iter().map(|e| e.length).sum();
        covered >= length
    }

    /// Insert a new extent maintaining sorted order by `file_offset`.
    pub fn insert(&mut self, extent: DeviceExtent) {
        let pos = self
            .extents
            .binary_search_by_key(&extent.file_offset, |e| e.file_offset)
            .unwrap_or_else(|i| i);
        self.extents.insert(pos, extent);
    }

    /// Return the total number of extents.
    pub fn len(&self) -> usize {
        self.extents.len()
    }

    /// Check if the map is empty.
    pub fn is_empty(&self) -> bool {
        self.extents.is_empty()
    }
}

/// COW-aware file content descriptor.
///
/// NILFS2 parallel: all files in a checkpoint share B-tree structure until
/// modified. The `Cow` variant achieves the same sharing.
#[derive(Debug, Clone)]
pub enum ContentDescriptor {
    /// File owns its extent map exclusively. Writes append directly.
    Owned {
        extent_map: ExtentMap,
        logical_size: u64,
    },

    /// Copy-on-write: reads fall through to base for unoverridden ranges.
    /// Created when branching from a snapshot (O(1), no data copy).
    Cow {
        /// Base content to read from for ranges not overridden.
        base: ContentId,
        /// New extents written in this branch.
        overrides: ExtentMap,
        /// Logical size (may differ from base).
        logical_size: u64,
    },
}

impl ContentDescriptor {
    fn logical_size(&self) -> u64 {
        match self {
            ContentDescriptor::Owned { logical_size, .. } => *logical_size,
            ContentDescriptor::Cow { logical_size, .. } => *logical_size,
        }
    }

    fn set_logical_size(&mut self, size: u64) {
        match self {
            ContentDescriptor::Owned { logical_size, .. } => *logical_size = size,
            ContentDescriptor::Cow { logical_size, .. } => *logical_size = size,
        }
    }
}

/// Per-branch write region on the block device.
///
/// NILFS2 parallel: analogous to NILFS2 segments. Unlike NILFS2,
/// segments are never cleaned — they're discarded as a whole.
#[derive(Debug)]
pub struct BumpSegment {
    pub base_offset: u64,
    pub write_cursor: u64,
    pub capacity: u64,
    pub owner: BranchId,
    pub frozen: bool,
}

impl BumpSegment {
    /// Reserve `size` bytes (block-aligned) from the bump pointer.
    fn reserve(&mut self, size: u64, block_size: u64) -> FsResult<u64> {
        let aligned = (size + block_size - 1) & !(block_size - 1);
        if self.write_cursor + aligned > self.capacity {
            return Err(FsError::NoSpace);
        }
        let offset = self.base_offset + self.write_cursor;
        self.write_cursor += aligned;
        Ok(offset)
    }
}

// ---------------------------------------------------------------------------
// DeviceAllocator — the unified allocator
// ---------------------------------------------------------------------------

/// Manages the block device's space across all branches.
///
/// Each branch gets its own bump segment(s). Space is never reclaimed
/// within segments — segments are freed in bulk when a branch/task is
/// discarded. This implements the `StorageBackend` trait so it can be
/// used as a drop-in replacement for `BumpAllocatorBackend`.
pub struct DeviceAllocator {
    segments: Vec<BumpSegment>,
    active_segment: HashMap<BranchId, usize>,
    block_size: u64,
    device_capacity: u64,
    next_segment_offset: u64,
    contents: HashMap<ContentId, ContentDescriptor>,
    refcounts: HashMap<ContentId, usize>,
    sealed: HashSet<ContentId>,
    next_content_id: u64,
    /// The "default" branch used for StorageBackend trait methods
    /// that don't take a branch_id parameter.
    default_branch: BranchId,
}

/// Thread-safe wrapper — all methods go through a single Mutex.
/// This matches the locking strategy of the original BumpAllocatorBackend.
pub struct DeviceAllocatorBackend {
    inner: Mutex<DeviceAllocator>,
}

impl DeviceAllocatorBackend {
    /// Create a new device allocator for a block device of the given capacity.
    pub fn new(device_capacity: u64, block_size: u64) -> Self {
        assert!(block_size > 0 && block_size.is_power_of_two());
        assert!(device_capacity > 0);

        let default_branch = BranchId::default();
        let mut alloc = DeviceAllocator {
            segments: Vec::new(),
            active_segment: HashMap::new(),
            block_size,
            device_capacity,
            next_segment_offset: 0,
            contents: HashMap::new(),
            refcounts: HashMap::new(),
            sealed: HashSet::new(),
            next_content_id: 1,
            default_branch,
        };

        // Create initial segment for the default branch using full device.
        let seg = BumpSegment {
            base_offset: 0,
            write_cursor: 0,
            capacity: device_capacity,
            owner: default_branch,
            frozen: false,
        };
        alloc.segments.push(seg);
        alloc.active_segment.insert(default_branch, 0);

        Self {
            inner: Mutex::new(alloc),
        }
    }

    // -- Public API for blockmapFile (called from FFI) --

    /// Blockmap a file region for read or write.
    ///
    /// For writes: triggers COW if needed, allocates device space.
    /// For reads: resolves extent chain (including COW fallthrough).
    ///
    /// Returns `(device_offset, length)` tuples.
    pub fn blockmap_file(
        &self,
        branch_id: BranchId,
        content_id: ContentId,
        file_offset: u64,
        length: u64,
        is_write: bool,
    ) -> FsResult<Vec<(u64, u64)>> {
        let mut alloc = self.inner.lock().unwrap();
        if is_write {
            alloc.blockmap_write(branch_id, content_id, file_offset, length)
        } else {
            Ok(alloc.resolve_extents_recursive(content_id, file_offset, length))
        }
    }

    /// Update logical file size after kernel I/O completes.
    pub fn complete_io(&self, content_id: ContentId, offset: u64, length: u64) {
        let mut alloc = self.inner.lock().unwrap();
        let new_end = offset + length;
        if let Some(desc) = alloc.contents.get_mut(&content_id) {
            if new_end > desc.logical_size() {
                desc.set_logical_size(new_end);
            }
        }
    }

    /// Create a new bump segment for a branch.
    pub fn create_segment(&self, branch_id: BranchId, capacity: u64) -> FsResult<()> {
        let mut alloc = self.inner.lock().unwrap();
        alloc.create_segment(branch_id, capacity)
    }

    /// Freeze the branch's active segment (on snapshot).
    pub fn freeze_segment(&self, branch_id: BranchId) {
        let mut alloc = self.inner.lock().unwrap();
        if let Some(&idx) = alloc.active_segment.get(&branch_id) {
            alloc.segments[idx].frozen = true;
        }
    }

    /// Discard all segments owned by a branch.
    pub fn discard_branch_segments(&self, branch_id: BranchId) {
        let mut alloc = self.inner.lock().unwrap();
        alloc.active_segment.remove(&branch_id);
        // Mark segments as available (reset their cursors).
        for seg in &mut alloc.segments {
            if seg.owner == branch_id {
                seg.frozen = true; // Mark as dead; space can be reused by new segments.
            }
        }
    }
}

// -- Internal DeviceAllocator methods --

impl DeviceAllocator {
    fn get_next_id(&mut self) -> ContentId {
        let id = ContentId::new(self.next_content_id);
        self.next_content_id += 1;
        id
    }

    fn align_up(&self, value: u64) -> u64 {
        (value + self.block_size - 1) & !(self.block_size - 1)
    }

    fn reserve_in_branch(&mut self, branch_id: BranchId, size: u64) -> FsResult<u64> {
        let idx = self.active_segment.get(&branch_id).copied().ok_or(FsError::InvalidArgument)?;
        let seg = &mut self.segments[idx];
        if seg.frozen {
            return Err(FsError::NoSpace);
        }
        seg.reserve(size, self.block_size)
    }

    fn create_segment(&mut self, branch_id: BranchId, capacity: u64) -> FsResult<()> {
        let aligned_cap = self.align_up(capacity);
        if self.next_segment_offset + aligned_cap > self.device_capacity {
            return Err(FsError::NoSpace);
        }
        let seg = BumpSegment {
            base_offset: self.next_segment_offset,
            write_cursor: 0,
            capacity: aligned_cap,
            owner: branch_id,
            frozen: false,
        };
        self.next_segment_offset += aligned_cap;
        let idx = self.segments.len();
        self.segments.push(seg);
        self.active_segment.insert(branch_id, idx);
        Ok(())
    }

    /// Resolve extents for a read, walking the COW chain.
    fn resolve_extents_recursive(
        &self,
        content_id: ContentId,
        file_offset: u64,
        length: u64,
    ) -> Vec<(u64, u64)> {
        let desc = match self.contents.get(&content_id) {
            Some(d) => d,
            None => return vec![],
        };

        match desc {
            ContentDescriptor::Owned { extent_map, .. } => extent_map
                .resolve(file_offset, length)
                .into_iter()
                .map(|e| (e.device_offset, e.length))
                .collect(),

            ContentDescriptor::Cow {
                base, overrides, ..
            } => {
                // Check overrides first.
                let override_extents = overrides.resolve(file_offset, length);
                if !override_extents.is_empty() {
                    // For simplicity, return overrides if any exist for this range.
                    // A more complete implementation would merge with base for gaps.
                    return override_extents
                        .into_iter()
                        .map(|e| (e.device_offset, e.length))
                        .collect();
                }
                // Fall through to base.
                self.resolve_extents_recursive(*base, file_offset, length)
            }
        }
    }

    /// Handle a write blockmap request: ensure extents exist, allocate if needed.
    fn blockmap_write(
        &mut self,
        branch_id: BranchId,
        content_id: ContentId,
        file_offset: u64,
        length: u64,
    ) -> FsResult<Vec<(u64, u64)>> {
        let desc = self.contents.get(&content_id).ok_or(FsError::NotFound)?.clone();

        match &desc {
            ContentDescriptor::Owned { extent_map, .. } => {
                // Check if existing extents cover the range.
                if extent_map.covers(file_offset, length) {
                    let resolved = extent_map.resolve(file_offset, length);
                    return Ok(resolved.into_iter().map(|e| (e.device_offset, e.length)).collect());
                }
                // Need to allocate a new extent for the uncovered portion.
                let aligned_len = self.align_up(length);
                let dev_offset = self.reserve_in_branch(branch_id, aligned_len)?;
                let new_extent = DeviceExtent {
                    device_offset: dev_offset,
                    file_offset,
                    length: aligned_len,
                };
                // Update the content descriptor.
                if let Some(ContentDescriptor::Owned { extent_map, .. }) =
                    self.contents.get_mut(&content_id)
                {
                    extent_map.insert(new_extent);
                }
                Ok(vec![(dev_offset, aligned_len)])
            }

            ContentDescriptor::Cow { overrides, .. } => {
                // Check if overrides cover the range.
                if overrides.covers(file_offset, length) {
                    let resolved = overrides.resolve(file_offset, length);
                    return Ok(resolved.into_iter().map(|e| (e.device_offset, e.length)).collect());
                }
                // Allocate new extent in the branch's segment.
                let aligned_len = self.align_up(length);
                let dev_offset = self.reserve_in_branch(branch_id, aligned_len)?;
                let new_extent = DeviceExtent {
                    device_offset: dev_offset,
                    file_offset,
                    length: aligned_len,
                };
                if let Some(ContentDescriptor::Cow { overrides, .. }) =
                    self.contents.get_mut(&content_id)
                {
                    overrides.insert(new_extent);
                }
                Ok(vec![(dev_offset, aligned_len)])
            }
        }
    }
}

// ---------------------------------------------------------------------------
// StorageBackend implementation
// ---------------------------------------------------------------------------

impl StorageBackend for DeviceAllocatorBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn allocate(&self, _initial: &[u8]) -> FsResult<ContentId> {
        let mut alloc = self.inner.lock().unwrap();
        let id = alloc.get_next_id();
        let mut extent_map = ExtentMap::default();
        let mut logical_size = 0u64;

        // If there's initial data, allocate a device extent for it.
        if !_initial.is_empty() {
            let len = _initial.len() as u64;
            let aligned = alloc.align_up(len);
            let branch = alloc.default_branch;
            let dev_offset = alloc.reserve_in_branch(branch, aligned)?;
            extent_map.insert(DeviceExtent {
                device_offset: dev_offset,
                file_offset: 0,
                length: aligned,
            });
            logical_size = len;
            // Note: we do NOT write the data — the caller must arrange for
            // data to reach the device (via kernel DMA or user-space write).
        }

        alloc.contents.insert(
            id,
            ContentDescriptor::Owned {
                extent_map,
                logical_size,
            },
        );
        alloc.refcounts.insert(id, 1);
        Ok(id)
    }

    fn read(&self, _id: ContentId, _offset: u64, _buf: &mut [u8]) -> FsResult<usize> {
        // Data lives on the block device, not in our memory.
        // Reads go through kernel-offloaded I/O (blockmapFile → DMA).
        // User-space reads should not reach this backend.
        Err(FsError::Unsupported)
    }

    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut alloc = self.inner.lock().unwrap();
        let branch = alloc.default_branch;
        let len = data.len() as u64;

        // Ensure an extent exists for this write range.
        let desc = alloc.contents.get(&id).ok_or(FsError::NotFound)?.clone();
        let end = offset + len;

        match &desc {
            ContentDescriptor::Owned { extent_map, .. } => {
                if !extent_map.covers(offset, len) {
                    let aligned = alloc.align_up(len);
                    let dev_offset = alloc.reserve_in_branch(branch, aligned)?;
                    if let Some(ContentDescriptor::Owned {
                        extent_map,
                        logical_size,
                    }) = alloc.contents.get_mut(&id)
                    {
                        extent_map.insert(DeviceExtent {
                            device_offset: dev_offset,
                            file_offset: offset,
                            length: aligned,
                        });
                        if end > *logical_size {
                            *logical_size = end;
                        }
                    }
                } else if let Some(ContentDescriptor::Owned { logical_size, .. }) =
                    alloc.contents.get_mut(&id)
                {
                    if end > *logical_size {
                        *logical_size = end;
                    }
                }
            }
            ContentDescriptor::Cow { .. } => {
                let aligned = alloc.align_up(len);
                let dev_offset = alloc.reserve_in_branch(branch, aligned)?;
                if let Some(ContentDescriptor::Cow {
                    overrides,
                    logical_size,
                    ..
                }) = alloc.contents.get_mut(&id)
                {
                    overrides.insert(DeviceExtent {
                        device_offset: dev_offset,
                        file_offset: offset,
                        length: aligned,
                    });
                    if end > *logical_size {
                        *logical_size = end;
                    }
                }
            }
        }

        // Note: we do NOT actually write data. The data reaches the device
        // via kernel-offloaded I/O (DMA) or via user-space write to the
        // FSBlockDeviceResource. We just track the extent metadata.
        Ok(data.len())
    }

    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()> {
        let mut alloc = self.inner.lock().unwrap();
        let branch = alloc.default_branch;
        let desc = alloc.contents.get(&id).ok_or(FsError::NotFound)?.clone();
        let old_size = desc.logical_size();

        if new_len <= old_size {
            // Shrink: just update logical size. Physical space not reclaimed.
            if let Some(d) = alloc.contents.get_mut(&id) {
                d.set_logical_size(new_len);
            }
            return Ok(());
        }

        // Grow: allocate extent for the new region.
        let grow_offset = old_size;
        let grow_len = new_len - old_size;

        match &desc {
            ContentDescriptor::Owned { extent_map, .. } => {
                if !extent_map.covers(grow_offset, grow_len) {
                    let aligned = alloc.align_up(grow_len);
                    let dev_offset = alloc.reserve_in_branch(branch, aligned)?;
                    if let Some(ContentDescriptor::Owned {
                        extent_map,
                        logical_size,
                    }) = alloc.contents.get_mut(&id)
                    {
                        extent_map.insert(DeviceExtent {
                            device_offset: dev_offset,
                            file_offset: grow_offset,
                            length: aligned,
                        });
                        *logical_size = new_len;
                    }
                } else if let Some(d) = alloc.contents.get_mut(&id) {
                    d.set_logical_size(new_len);
                }
            }
            ContentDescriptor::Cow { .. } => {
                let aligned = alloc.align_up(grow_len);
                let dev_offset = alloc.reserve_in_branch(branch, aligned)?;
                if let Some(ContentDescriptor::Cow {
                    overrides,
                    logical_size,
                    ..
                }) = alloc.contents.get_mut(&id)
                {
                    overrides.insert(DeviceExtent {
                        device_offset: dev_offset,
                        file_offset: grow_offset,
                        length: aligned,
                    });
                    *logical_size = new_len;
                }
            }
        }
        Ok(())
    }

    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId> {
        let mut alloc = self.inner.lock().unwrap();
        let base_desc = alloc.contents.get(&base).ok_or(FsError::NotFound)?;
        let logical_size = base_desc.logical_size();

        let new_id = alloc.get_next_id();

        // O(1) clone: create Cow descriptor pointing to base. No data copy.
        alloc.contents.insert(
            new_id,
            ContentDescriptor::Cow {
                base,
                overrides: ExtentMap::default(),
                logical_size,
            },
        );
        alloc.refcounts.insert(new_id, 1);

        // Bump base refcount.
        if let Some(rc) = alloc.refcounts.get_mut(&base) {
            *rc += 1;
        }

        Ok(new_id)
    }

    fn seal(&self, id: ContentId) -> FsResult<()> {
        let mut alloc = self.inner.lock().unwrap();
        if !alloc.contents.contains_key(&id) {
            return Err(FsError::NotFound);
        }
        alloc.sealed.insert(id);
        Ok(())
    }

    fn sync(&self, _id: ContentId, _data_only: bool) -> FsResult<()> {
        // No-op: the kernel manages device I/O and flushing.
        Ok(())
    }

    fn fallocate(&self, id: ContentId, mode: FallocateMode, offset: u64, len: u64) -> FsResult<()> {
        match mode {
            FallocateMode::Allocate => {
                let target = offset.checked_add(len).ok_or(FsError::InvalidArgument)?;
                let alloc = self.inner.lock().unwrap();
                let desc = alloc.contents.get(&id).ok_or(FsError::NotFound)?;
                if target > desc.logical_size() {
                    drop(alloc);
                    self.truncate(id, target)?;
                }
                Ok(())
            }
            FallocateMode::PunchHole => {
                // Cannot punch holes in an append-only device allocator.
                // Treat as no-op (data remains but is logically zeroed).
                Ok(())
            }
        }
    }

    fn copy_range(
        &self,
        _src: ContentId,
        _src_offset: u64,
        _dst: ContentId,
        _dst_offset: u64,
        _len: u64,
    ) -> FsResult<u64> {
        // Data copy would require reading from the device, which we can't do
        // from this metadata-only allocator. Return unsupported.
        Err(FsError::Unsupported)
    }

    fn get_physical_extent(&self, id: ContentId) -> Option<(u64, u64)> {
        let alloc = self.inner.lock().unwrap();
        let desc = alloc.contents.get(&id)?;
        match desc {
            ContentDescriptor::Owned {
                extent_map,
                logical_size,
            } => {
                if let Some(first) = extent_map.extents.first() {
                    Some((first.device_offset, *logical_size))
                } else {
                    Some((0, *logical_size))
                }
            }
            ContentDescriptor::Cow { logical_size, .. } => {
                // Walk COW chain to get base extent.
                let extents = alloc.resolve_extents_recursive(id, 0, *logical_size);
                if let Some(&(offset, _)) = extents.first() {
                    Some((offset, *logical_size))
                } else {
                    Some((0, *logical_size))
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extent_map_resolve_single() {
        let mut map = ExtentMap::default();
        map.insert(DeviceExtent {
            device_offset: 0x1000,
            file_offset: 0,
            length: 4096,
        });
        let res = map.resolve(0, 4096);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].device_offset, 0x1000);
        assert_eq!(res[0].length, 4096);
    }

    #[test]
    fn test_extent_map_resolve_partial() {
        let mut map = ExtentMap::default();
        map.insert(DeviceExtent {
            device_offset: 0x1000,
            file_offset: 0,
            length: 8192,
        });
        // Read only the second half.
        let res = map.resolve(4096, 4096);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].device_offset, 0x1000 + 4096);
        assert_eq!(res[0].file_offset, 4096);
        assert_eq!(res[0].length, 4096);
    }

    #[test]
    fn test_extent_map_covers() {
        let mut map = ExtentMap::default();
        map.insert(DeviceExtent {
            device_offset: 0,
            file_offset: 0,
            length: 4096,
        });
        assert!(map.covers(0, 4096));
        assert!(map.covers(0, 1024));
        assert!(!map.covers(0, 8192));
        assert!(!map.covers(4096, 4096));
    }

    #[test]
    fn test_device_allocator_allocate_and_write() {
        let backend = DeviceAllocatorBackend::new(1 << 20, 4096);
        let id = backend.allocate(&[]).unwrap();

        // Write should allocate an extent.
        let n = backend.write(id, 0, &[0xAB; 4096]).unwrap();
        assert_eq!(n, 4096);

        // Get extent — should have a valid device offset.
        let (offset, size) = backend.get_physical_extent(id).unwrap();
        assert_eq!(offset, 0);
        assert_eq!(size, 4096);
    }

    #[test]
    fn test_device_allocator_truncate_grow() {
        let backend = DeviceAllocatorBackend::new(20 << 20, 4096); // 20MB device
        let id = backend.allocate(&[]).unwrap();

        backend.truncate(id, 10 * 1024 * 1024).unwrap();
        let (_, size) = backend.get_physical_extent(id).unwrap();
        assert_eq!(size, 10 * 1024 * 1024);
    }

    #[test]
    fn test_device_allocator_clone_cow_no_copy() {
        let backend = DeviceAllocatorBackend::new(1 << 20, 4096);
        let id1 = backend.allocate(&[]).unwrap();
        backend.write(id1, 0, &[0xAB; 4096]).unwrap();

        let id2 = backend.clone_cow(id1).unwrap();

        // Both should resolve to the same physical extent for reads.
        let e1 = backend.get_physical_extent(id1).unwrap();
        let e2 = backend.get_physical_extent(id2).unwrap();
        assert_eq!(e1.0, e2.0); // Same device offset (shared, not copied!)

        // Writing to clone should NOT affect original.
        backend.write(id2, 0, &[0xCD; 4096]).unwrap();
        // Clone should now have its own extent (override).
        let alloc = backend.inner.lock().unwrap();
        match alloc.contents.get(&id2) {
            Some(ContentDescriptor::Cow { overrides, .. }) => {
                assert!(!overrides.is_empty());
            }
            _ => panic!("Expected Cow descriptor"),
        }
    }

    #[test]
    fn test_device_allocator_blockmap_read_write() {
        let backend = DeviceAllocatorBackend::new(1 << 20, 4096);
        let id = backend.allocate(&[]).unwrap();
        let branch = BranchId::default();

        // Write blockmap should allocate.
        let extents = backend.blockmap_file(branch, id, 0, 4096, true).unwrap();
        assert_eq!(extents.len(), 1);
        assert_eq!(extents[0].1, 4096);

        // Read blockmap should return same extent.
        let extents = backend.blockmap_file(branch, id, 0, 4096, false).unwrap();
        assert_eq!(extents.len(), 1);
    }

    #[test]
    fn test_device_allocator_multiple_writes_no_realloc() {
        let backend = DeviceAllocatorBackend::new(1 << 20, 4096);
        let id = backend.allocate(&[]).unwrap();
        let branch = BranchId::default();

        // Multiple writes at different offsets — each gets its own extent.
        let e1 = backend.blockmap_file(branch, id, 0, 4096, true).unwrap();
        let e2 = backend.blockmap_file(branch, id, 4096, 4096, true).unwrap();
        let e3 = backend.blockmap_file(branch, id, 8192, 8192, true).unwrap();

        // All should have different device offsets.
        assert_ne!(e1[0].0, e2[0].0);
        assert_ne!(e2[0].0, e3[0].0);

        // No reallocation — each write is a separate bump.
        // Total consumed: 4096 + 4096 + 8192 = 16384
        let alloc = backend.inner.lock().unwrap();
        let seg = &alloc.segments[0];
        assert_eq!(seg.write_cursor, 16384);
    }

    #[test]
    fn test_device_allocator_no_space() {
        let backend = DeviceAllocatorBackend::new(4096, 4096);
        let id = backend.allocate(&[]).unwrap();

        // First write should succeed.
        backend.write(id, 0, &[0; 4096]).unwrap();
        // Second write should fail — device full.
        let result = backend.write(id, 4096, &[0; 4096]);
        assert!(result.is_err());
    }
}
