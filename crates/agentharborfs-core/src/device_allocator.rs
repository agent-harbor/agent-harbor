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

/// `size` rounded up to a whole number of blocks (`block_size` is a power of
/// two), or [`FsError::NoSpace`] when that does not fit in a `u64`: no device
/// holds it, and wrapped it comes out small, so a check against the space
/// left passes and the blocks it then claims are ones handed out already.
fn align_up_to(size: u64, block_size: u64) -> FsResult<u64> {
    size.checked_add(block_size - 1)
        .map(|end| end & !(block_size - 1))
        .ok_or(FsError::NoSpace)
}

impl BumpSegment {
    /// Reserve `size` bytes (block-aligned) from the bump pointer.
    ///
    /// The bound is `aligned > capacity - write_cursor`, which cannot
    /// overflow (`write_cursor <= capacity` always). Until 2026-12-12 it was
    /// `write_cursor + aligned > capacity`: for a size near `u64::MAX` the sum
    /// wrapped, the check passed, and the cursor wrapped back over blocks the
    /// segment had handed out, so the next reservation was given them again.
    fn reserve(&mut self, size: u64, block_size: u64) -> FsResult<u64> {
        let aligned = align_up_to(size, block_size)?;
        if aligned > self.capacity - self.write_cursor {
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
///
/// No two segments share a block: the pool segment ([`POOL_SEGMENT`]) starts
/// out over the whole device, and every other segment is carved from the
/// part of it the pool has not handed out ([`DeviceAllocator::create_segment`]).
/// A block is in one segment, and a segment hands each of its blocks out
/// once, so no two files — of one branch or of two — are given the same
/// block.
pub struct DeviceAllocator {
    segments: Vec<BumpSegment>,
    active_segment: HashMap<BranchId, usize>,
    block_size: u64,
    contents: HashMap<ContentId, ContentDescriptor>,
    refcounts: HashMap<ContentId, usize>,
    sealed: HashSet<ContentId>,
    next_content_id: u64,
    /// The "default" branch used for StorageBackend trait methods
    /// that don't take a branch_id parameter.
    default_branch: BranchId,
}

/// The index in [`DeviceAllocator::segments`] of the pool segment: the default
/// branch's first segment, which [`DeviceAllocatorBackend::new`] lays over the
/// whole device. It holds every block no other segment holds; a new segment
/// is carved from the top of the part it has not handed out.
const POOL_SEGMENT: usize = 0;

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
            contents: HashMap::new(),
            refcounts: HashMap::new(),
            sealed: HashSet::new(),
            next_content_id: 1,
            default_branch,
        };

        // Create initial segment for the default branch using full device:
        // the pool segment (`POOL_SEGMENT`), which later segments are carved
        // from.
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
        // Dead: no more writes. Their blocks are not handed out again — a
        // clone in another branch may still read them through its `Cow`
        // base — and only the pool's unreserved tail is carved from.
        for seg in &mut alloc.segments {
            if seg.owner == branch_id {
                seg.frozen = true;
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

    fn align_up(&self, value: u64) -> FsResult<u64> {
        align_up_to(value, self.block_size)
    }

    fn reserve_in_branch(&mut self, branch_id: BranchId, size: u64) -> FsResult<u64> {
        let idx = self.active_segment.get(&branch_id).copied().ok_or(FsError::InvalidArgument)?;
        let seg = &mut self.segments[idx];
        if seg.frozen {
            return Err(FsError::NoSpace);
        }
        seg.reserve(size, self.block_size)
    }

    /// Carve a segment of `capacity` bytes (rounded up to whole blocks) for
    /// `branch_id` and make it the branch's active segment; `NoSpace` when
    /// the pool has fewer blocks it has not handed out.
    ///
    /// The segment is the top of the pool's unreserved tail: the pool
    /// ([`POOL_SEGMENT`]) shrinks by `capacity`, never below its write
    /// cursor, so the new segment holds no block another segment holds or
    /// handed out, and the default branch keeps every block no other segment
    /// holds. A frozen or discarded pool still gives up its tail: freezing
    /// stops writes, and the tail holds no data.
    ///
    /// Until 2026-12-12 the segment was placed at a device carve pointer
    /// that `new` left at 0, although the pool already covered the whole
    /// device: the new segment lay over the pool, and the default branch and
    /// the new segment's branch were handed the same blocks.
    fn create_segment(&mut self, branch_id: BranchId, capacity: u64) -> FsResult<()> {
        let aligned_cap = self.align_up(capacity)?;
        let pool = &mut self.segments[POOL_SEGMENT];
        if aligned_cap > pool.capacity - pool.write_cursor {
            return Err(FsError::NoSpace);
        }
        pool.capacity -= aligned_cap;
        let seg = BumpSegment {
            base_offset: pool.base_offset + pool.capacity,
            write_cursor: 0,
            capacity: aligned_cap,
            owner: branch_id,
            frozen: false,
        };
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
                let aligned_len = self.align_up(length)?;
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
                let aligned_len = self.align_up(length)?;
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
            let aligned = alloc.align_up(len)?;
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
                    let aligned = alloc.align_up(len)?;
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
                let aligned = alloc.align_up(len)?;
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
                    let aligned = alloc.align_up(grow_len)?;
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
                let aligned = alloc.align_up(grow_len)?;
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

    // ── No block is handed out twice ────────────────────────────────────

    const BLOCK: u64 = 4096;

    /// A write of `len` bytes at offset 0 of a new file in `branch`: the
    /// device ranges it was given, each with the branch.
    fn write_new_file(
        backend: &DeviceAllocatorBackend,
        branch: BranchId,
        len: u64,
    ) -> Vec<(BranchId, u64, u64)> {
        let id = backend.allocate(&[]).expect("allocate");
        let given = backend.blockmap_file(branch, id, 0, len, true).expect("blockmap write");
        given.into_iter().map(|(offset, len)| (branch, offset, len)).collect()
    }

    /// Every range in `given` lies on the device, and no two share a byte.
    fn assert_disjoint_on_device(given: &[(BranchId, u64, u64)], device_capacity: u64) {
        let mut sorted = given.to_vec();
        sorted.sort_by_key(|&(_, offset, _)| offset);
        for &(branch, offset, len) in &sorted {
            assert!(
                offset.checked_add(len).is_some_and(|end| end <= device_capacity),
                "branch {branch} was given [{offset}, +{len}) beyond the device ({device_capacity})"
            );
        }
        for pair in sorted.windows(2) {
            let (a_branch, a_offset, a_len) = pair[0];
            let (b_branch, b_offset, b_len) = pair[1];
            assert!(
                a_offset + a_len <= b_offset,
                "blocks given twice: branch {a_branch} got [{a_offset}, +{a_len}) and branch \
                 {b_branch} got [{b_offset}, +{b_len})"
            );
        }
    }

    /// The default branch and a branch with a segment of its own write in
    /// turn: each is given blocks the other was not.
    ///
    /// Until 2026-12-12 `DeviceAllocatorBackend::new` gave the default
    /// branch a segment over the whole device but left the device's carve
    /// pointer at 0, so `create_segment` placed the next branch's segment at
    /// offset 0 too, over the default branch's: the first write of each
    /// branch was given `[0, 4096)`, and the kernel would DMA both files'
    /// data into the same blocks.
    #[test]
    fn interleaved_writes_of_two_branches_are_given_disjoint_blocks() {
        let device_capacity = 64 * BLOCK;
        let backend = DeviceAllocatorBackend::new(device_capacity, BLOCK);
        let main = BranchId::default();
        let task = BranchId(7);
        backend.create_segment(task, 16 * BLOCK).expect("segment for the task branch");

        let mut given = Vec::new();
        for _ in 0..8 {
            for branch in [main, task] {
                given.extend(write_new_file(&backend, branch, BLOCK));
            }
        }
        assert_eq!(given.len(), 16);
        assert_disjoint_on_device(&given, device_capacity);
    }

    /// Branches writing from several threads at once, each in its own
    /// segment, beside the default branch: no range is given twice.
    #[test]
    fn concurrent_writes_of_many_branches_are_given_disjoint_blocks() {
        let device_capacity = 256 * BLOCK;
        let backend = std::sync::Arc::new(DeviceAllocatorBackend::new(device_capacity, BLOCK));
        let branches: Vec<BranchId> = (1..=4).map(BranchId).collect();
        // Each writer below takes 36 blocks: 4 x 40 carved, 96 left to the
        // default branch.
        for &branch in &branches {
            backend.create_segment(branch, 40 * BLOCK).expect("segment");
        }
        let writers: Vec<_> = std::iter::once(BranchId::default())
            .chain(branches.iter().copied())
            .map(|branch| {
                let backend = std::sync::Arc::clone(&backend);
                std::thread::spawn(move || {
                    (0..24)
                        .flat_map(|i| {
                            // One and two blocks, so ranges of both sizes interleave.
                            let len = BLOCK * (1 + (i % 2));
                            write_new_file(&backend, branch, len)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let given: Vec<_> =
            writers.into_iter().flat_map(|writer| writer.join().expect("writer")).collect();
        assert_eq!(given.len(), 5 * 24);
        assert_disjoint_on_device(&given, device_capacity);
    }

    /// A segment is carved only from blocks no branch holds: the default
    /// branch's segment gives up its unused tail, never a block it handed
    /// out, and then stops at the new segment's first block.
    #[test]
    fn a_segment_is_carved_only_from_blocks_no_branch_holds() {
        let device_capacity = 8 * BLOCK;
        let backend = DeviceAllocatorBackend::new(device_capacity, BLOCK);
        let main = BranchId::default();
        let task = BranchId(9);
        let mut given = write_new_file(&backend, main, 3 * BLOCK);

        // Five blocks are left; six are not to be had.
        assert!(matches!(
            backend.create_segment(task, 6 * BLOCK),
            Err(FsError::NoSpace)
        ));
        backend.create_segment(task, 4 * BLOCK).expect("four of the five free blocks");

        given.extend(write_new_file(&backend, task, 4 * BLOCK));
        // The default branch has one block left, and nothing more.
        given.extend(write_new_file(&backend, main, BLOCK));
        let id = backend.allocate(&[]).expect("allocate");
        assert!(matches!(
            backend.blockmap_file(main, id, 0, BLOCK, true),
            Err(FsError::NoSpace)
        ));
        assert!(matches!(
            backend.blockmap_file(task, id, 0, BLOCK, true),
            Err(FsError::NoSpace)
        ));
        assert_disjoint_on_device(&given, device_capacity);
    }

    /// A size so large that aligning it, or adding it to a cursor, would
    /// overflow `u64` is refused: wrapped, it moved a bump pointer back over
    /// blocks it had handed out, or carved a segment over others.
    #[test]
    fn sizes_that_overflow_are_refused_not_wrapped() {
        let device_capacity = 16 * BLOCK;
        let backend = DeviceAllocatorBackend::new(device_capacity, BLOCK);
        let main = BranchId::default();

        assert!(matches!(
            backend.create_segment(BranchId(3), u64::MAX),
            Err(FsError::NoSpace)
        ));
        assert!(matches!(
            backend.create_segment(BranchId(3), u64::MAX - BLOCK),
            Err(FsError::NoSpace)
        ));

        let mut given = write_new_file(&backend, main, BLOCK);
        let id = backend.allocate(&[]).expect("allocate");
        // Block-aligned already: the cursor plus this wraps to 0.
        assert!(matches!(
            backend.blockmap_file(main, id, 0, u64::MAX - (BLOCK - 1), true),
            Err(FsError::NoSpace)
        ));
        assert!(matches!(
            backend.blockmap_file(main, id, 0, u64::MAX, true),
            Err(FsError::NoSpace)
        ));
        assert!(matches!(
            backend.truncate(id, u64::MAX),
            Err(FsError::NoSpace)
        ));
        // The cursor did not move back: the next block is a new one.
        given.extend(write_new_file(&backend, main, BLOCK));
        assert_disjoint_on_device(&given, device_capacity);
    }
}
