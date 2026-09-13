<!-- cspell:ignore blockmap fuseblk NUMSECTORS mydev newfs mymount rdisk SPARSEBUNDLE sparsebundle Blockmap lowlevel -->
<!-- markdownlint-disable MD052 -->

# FSKit kernel-offloaded I/O vs FUSE and WinFsp

**Audience:** filesystem and platform engineers  
**Purpose:** clarify the difference between:

1. **lower-file passthrough** (for example, Linux FUSE passthrough), and
2. **logical-to-physical mapping onto a block device** (FSKit kernel-offloaded I/O, and to a lesser extent FUSE `bmap` / `fuseblk`).

---

## Executive summary

These systems expose **different acceleration models**.

- **Linux FUSE passthrough** is **file-object based**. The daemon registers a **backing file descriptor** with the kernel, gets a `backing_id`, and on `OPEN` can tell the kernel: **for file X, use this lower file directly**. This is the closest model to “supply file Y when someone opens file X.” [1]
- **FSKit kernel-offloaded I/O** is **block-device / extent based**. Your filesystem implementation is asked to map a file’s logical byte range onto extents in an `FSBlockDeviceResource` using `blockmapFile(...)` and `FSExtentPacker.packExtent(...)`. This is closer to: **for file X at offset N, the bytes live at physical offset P on this block device**. [2][3][4]
- **FUSE `bmap` / `fuseblk`** is the closest Linux concept to FSKit’s model, but it is narrower: it maps **block index within file -> block index within device**, rather than returning a richer set of byte-range extents. [5]
- **WinFsp passthrough** is still primarily **file / handle based**, not documented as a physical-block-mapping interface. Its published design centers on forwarding filesystem requests through WinFsp queues, optionally to a kernel provider, not on supplying device offsets for file data. [6][7][8]

The single most important distinction is:

> **FSKit kernel-offloaded I/O is not “substitute lower file Y for file X.” It is “tell the kernel where file X’s bytes live on a backing block device.”** [1][2][3][4]

---

## Comparison at a glance

| System / feature                  | Core idea                                                                                 | Unit of indirection            | Typical backing object               | Closest mental model                         |
| --------------------------------- | ----------------------------------------------------------------------------------------- | ------------------------------ | ------------------------------------ | -------------------------------------------- |
| **Linux FUSE passthrough**        | Kernel performs I/O directly on a lower file                                              | File descriptor / backing file | A regular file on a lower filesystem | “Open X -> really use lower file Y”          |
| **FSKit kernel-offloaded I/O**    | Filesystem returns extents so kernel can do I/O against a device                          | Physical offsets / extents     | `FSBlockDeviceResource`              | “File range -> device offsets”               |
| **Linux FUSE `bmap` / `fuseblk`** | Filesystem maps file blocks to device blocks                                              | Block indices                  | Block-device-backed filesystem       | “File block -> device block”                 |
| **WinFsp passthrough**            | Filesystem keeps a real lower `HANDLE` in per-open state and services ops via that handle | Windows file handle            | Lower file / directory on NTFS, etc. | “Open X -> retain lower handle Y in user FS” |

---

## 1) FSKit kernel-offloaded I/O: what it is

The public FSKit surface for offloaded I/O is the `FSVolumeKernelOffloadedIOOperations` protocol. Its required methods include `blockmapFile(...)` and `completeIO(...)`, and related methods include `createFile(...)`, `lookupItem(...)`, and `preallocateSpace(...)`. [2][9]

The shape of the API matters:

- `blockmapFile(item, offset, length, flags, operationID, packer, replyHandler)` asks your filesystem to describe how a file range is backed. [2]
- `FSExtentPacker.packExtent(resource, type, logicalOffset, physicalOffset, length)` takes an **`FSBlockDeviceResource`**, not a path URL resource or a lower file handle. [3]
- `FSBlockDeviceResource` exposes block-device-like properties such as `BsdName`, `BlockCount`, `BlockSize`, `PhysicalBlockSize`, and `Writable`. [4]

That API shape strongly indicates that FSKit’s fast path is **device extent mapping**, not lower-file substitution. [2][3][4]

### Practical interpretation

In practice, your FSKit extension still owns the filesystem’s **metadata and namespace logic**. The kernel does **not** learn your on-disk B-tree or extent-tree format directly. Instead, when offloaded I/O is possible, FSKit asks _you_ to translate:

- file + logical offset + length  
  into
- one or more extents on the backing block device. [2][3]

So for a conventional on-disk filesystem, `blockmapFile(...)` is conceptually where you consult your own inode / B-tree / extent metadata and reply with the relevant physical ranges. [2][3]

### What this is not

It is **not** the same abstraction as Linux FUSE passthrough, where the daemon registers a lower file descriptor and tells the kernel to use that file object directly. [1]

---

## 2) What counts as a “block device” in FSKit?

Publicly, FSKit’s offloaded-I/O path is tied to `FSBlockDeviceResource`, which is device-oriented down to the property names (`BsdName`, `BlockSize`, `PhysicalBlockSize`, etc.). [4]

Apple DTS stated this directly in an FSKit forum answer:

> `FSVolumeKernelOffloadedIOOperations` works by **passing dev node offsets into the kernel**, so **you can't use it without a dev node**. [10]

That implies the backing object is not just “any byte source.” It needs to be something the system exposes as a **device node**.

### Consequences

- **Raw disk / partition** — yes, this is the most natural case. [4][10]
- **Regular file** — not directly as an `FSBlockDeviceResource`. For path-backed resources, FSKit has `FSPathURLResource`, which is the path-style resource type. [11][12]
- **Shared memory region** — there is no published FSKit API indicating that a raw shared-memory segment can be used directly as an `FSBlockDeviceResource`. The documented requirement is a device node. [10]

### Important nuance: a file can still participate indirectly

Apple DTS also points out that `hdiutil` can be used with `diskimage-class=CRawDiskImage`, which can publish a device node backed by a file. That does **not** make the file itself a block device; it means another layer exposes it **as** a device node. [10][13]

This is the same general pattern as disk image mounting on macOS: a container file can be turned into an artificial block device first, and then a filesystem can target that block device. [10]

---

## 3) macOS RAM disks are relevant here

A particularly important macOS detail is that the system can create a **memory-backed block device**.

The `hdiutil` man page explicitly documents:

- `hdiutil attach -nomount ram://...` creates a RAM-backed device, and
- `-nomount` is identical to `-mount suppressed`, meaning the device can exist **before any filesystem is created or mounted**. [13]

The man page even gives this example:

```sh
NUMSECTORS=128000       # a sector is 512 bytes
mydev=`hdiutil attach -nomount ram://$NUMSECTORS`
newfs_hfs $mydev
mkdir /tmp/mymount
mount -t hfs $mydev /tmp/mymount
```

This is important because it means macOS can provide a **block device that is memory-backed rather than disk-backed**, and that device exists first as a device node. [13]

### Why this matters to FSKit

If the requirement for FSKit kernel-offloaded I/O is a **dev node** whose offsets the kernel can use, then a RAM disk is conceptually much closer to the required shape than a plain file or a shared-memory buffer with no device representation. [10][13]

This does **not** by itself prove that every FSKit design can or should use a RAM disk for offloaded I/O. But it does matter for architecture discussions because it weakens the oversimplified claim that FSKit offloaded I/O requires a _physical_ disk. Publicly, the stronger claim is:

> FSKit offloaded I/O requires a **device node / block-device style backing resource**. That device may be synthetic, including a memory-backed RAM disk. [4][10][13]

### `/dev/diskN` vs `/dev/rdiskN`

On macOS, the `hdiutil` man page distinguishes:

- `/dev/diskN` = buffered block-special device, primarily used by kernel filesystem code
- `/dev/rdiskN` = character-special “raw” BSD device, closer to the physical device and forcing block-aligned I/O [14]

So if someone says “raw block device” informally, they may mean either:

1. “an unformatted disk-like device,” or
2. specifically the BSD raw device node form, typically `/dev/rdiskN`. [14]

---

## 4) Linux FUSE: two different ideas that should not be conflated

### 4.1 FUSE passthrough

FUSE passthrough is explicitly **backing-file based**.

The daemon:

1. registers a lower file descriptor with the FUSE kernel module,
2. receives a `backing_id`, and
3. on `OPEN` / `CREATE`, returns `FOPEN_PASSTHROUGH` with that `backing_id`. [1]

The result is that reads, writes, `splice`, and `mmap` can bypass the user-space daemon for that file and operate on the registered lower file. [1]

This is the cleanest match for the pattern:

> “When someone opens file X in my virtual filesystem, actually use lower file Y.”

### 4.2 FUSE `bmap` / `fuseblk`

FUSE also has a more block-device-oriented mechanism: `bmap`.

libfuse documents `bmap` as:

> “Map block index within file to block index within device” and notes that this only makes sense for block-device-backed filesystems mounted with the `blkdev` option. [5]

This is the Linux concept that is **closest to FSKit kernel-offloaded I/O**, because it is also about **mapping file storage onto a backing device** rather than naming a lower file object. [5]

The difference is mostly in richness and granularity:

- **FUSE passthrough** -> lower file object / FD [1]
- **FUSE `bmap`** -> file-block to device-block mapping [5]
- **FSKit kernel-offloaded I/O** -> logical byte range to one or more extents on an `FSBlockDeviceResource` [2][3][4]

---

## 5) WinFsp: closer to FUSE passthrough than to FSKit extents

WinFsp’s published “passthrough filesystem” model is still file / handle based.

In the tutorial, the lower backing object is a normal Windows `HANDLE`, stored in per-open state (`FileContext`), and `Read` / `Write` use `ReadFile` / `WriteFile` on that handle. [6]

WinFsp’s design docs also make two points relevant to this comparison:

- WinFsp presents “disk-like” filesystems to Windows, but **does not implement a real disk device**; IRP's directed at the virtual volume device are “mostly ignored.” [7]
- For user-mode and provider-based designs, the core model is still **queueing filesystem requests**, having an external filesystem process or provider act on them, and sending responses back. [7][8]

So WinFsp’s documented model is not “give the kernel physical offsets for file data on a backing block device.” It is much closer to:

> “retain or derive the lower handle / lower object and satisfy filesystem requests using that.” [6][7][8]

---

## 6) Sparse files and grow-on-write block devices

APFS supports sparse files natively. Apple's APFS guide lists "Sparse files" as a feature, and Apple Archive docs refer to using APFS sparse file support when available.

`hdiutil` can create file-backed disk images that start small and grow as data is written:

- **SPARSE** (`-type SPARSE`): A single-file read/write image that "expands as it is filled with data."
- **SPARSEBUNDLE** (`-type SPARSEBUNDLE`): A banded image bundle whose band files grow as written. Apple recommends this format for persistent sparse images.

```sh
# Single sparse file image (virtual 100 GB, physical size grows on demand)
hdiutil create -type SPARSE -fs APFS -size 100g MyDisk.sparseimage

# Sparse bundle (directory of bands; preferred for long-lived images)
hdiutil create -type SPARSEBUNDLE -fs APFS -size 100g MyDisk.sparsebundle
```

Practical notes:

- A sparse image is capped by the maximum size specified at creation time.
- The host filesystem must have enough free space for eventual growth.
- `hdiutil compact` can reclaim unused space for sparse images containing APFS or HFS+.

### Relevance to AgentHarborFS

Since AgentHarborFS preserves all data (even deleted files become part of history), a **bump-pointer allocator** over a block device is a natural fit for kernel-offloaded I/O with FSKit. The block device can be either:

- A **RAM disk** (`hdiutil attach -nomount ram://...`) for maximum performance, or
- A **sparse file-backed block device** (`hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount <file>`) for larger-than-memory workloads.

The append-only nature of AgentHarborFS data means the bump-pointer allocator never needs to reclaim space within the device—it simply advances the write pointer. When a branch is discarded, the entire backing device (RAM disk or sparse file) can be deleted, making cleanup trivial.

---

## 7) Architecture guidance

### Use FSKit kernel-offloaded I/O when

Use it when your data is naturally representable as ranges on a block device, for example:

- a real on-disk filesystem image,
- a partition or whole-disk device,
- a synthetic block device, or
- a memory-backed RAM disk exposed as a device node. [4][10][13]

In that model, your extension owns the metadata logic and answers “where do these bytes live on the device?” [2][3]

### Do not expect FSKit kernel-offloaded I/O to behave like FUSE passthrough when

Do not expect it to help if your design fundamentally wants to:

- redirect file X to unrelated lower file Y,
- synthesize file contents from transforms or decompression on the fly,
- splice together data from multiple unrelated sources that are not directly exposed as ranges on one device, or
- use an in-memory buffer that is not represented as a device node. [1][10][11]

For those designs, the normal FSKit read/write path is the more natural fit, even if it is currently less optimized. Apple DTS explicitly noted that the `FSVolumeReadWriteOperations` path had not yet received much optimization in late 2025. [10][15]

### Linux design heuristic

- If the right abstraction is **lower file substitution**, think **FUSE passthrough**. [1]
- If the right abstraction is **file blocks mapped to device blocks**, think **FUSE `bmap` / `fuseblk`**. [5]

### Windows design heuristic

- If the right abstraction is **lower handles and request forwarding**, think **WinFsp passthrough** or possibly a kernel provider. [6][8]
- Do not expect a published WinFsp feature analogous to FSKit’s “return extents on a backing block device for this file range.” [6][7][8]

---

## 8) Practical one-line mental models

- **FUSE passthrough**: “Here is the lower file object; use it directly.” [1]
- **FSKit kernel-offloaded I/O**: “Here is where this file range lives on the device.” [2][3][4]
- **FUSE `bmap`**: “This file block corresponds to that device block.” [5]
- **WinFsp passthrough**: “Keep the lower handle and service operations through it.” [6]

---

## References

[1] Linux kernel docs, **FUSE Passthrough**: <https://docs.kernel.org/filesystems/fuse/fuse-passthrough.html>

[2] Microsoft Learn mirror of Apple bindings, **FSVolumeKernelOffloadedIOOperations / BlockmapFile**: <https://learn.microsoft.com/en-us/dotnet/api/fskit.ifsvolumekerneloffloadediooperations.blockmapfile?view=net-macos-26.0-10.0>

[3] Microsoft Learn mirror of Apple bindings, **FSExtentPacker.PackExtent**: <https://learn.microsoft.com/en-us/dotnet/api/fskit.fsextentpacker.packextent?view=net-macos-26.0-10.0>

[4] Microsoft Learn mirror of Apple bindings, **FSBlockDeviceResource**: <https://learn.microsoft.com/en-us/dotnet/api/fskit.fsblockdeviceresource?view=net-macos-26.0-10.0>

[5] libfuse docs, **`fuse_operations::bmap`** and **`fuse_lowlevel_ops::bmap`**: <https://libfuse.github.io/doxygen/structfuse__operations.html>, <https://libfuse.github.io/doxygen/structfuse__lowlevel__ops.html>

[6] WinFsp tutorial, **passthrough filesystem** and lower `HANDLE` based reads/writes: <https://winfsp.dev/doc/WinFsp-Tutorial/>

[7] WinFsp design docs, **virtual volume device / not a real disk device / IRP handling**: <https://winfsp.dev/doc/WinFsp-Design/>

[8] WinFsp kernel-mode file systems docs, **provider I/O queue model**: <https://winfsp.dev/doc/WinFsp-Kernel-Mode-File-Systems/>

[9] Microsoft Learn mirror of Apple bindings, **FSVolumeKernelOffloadedIOOperations interface**: <https://learn.microsoft.com/en-us/dotnet/api/fskit.ifsvolumekerneloffloadediooperations?view=net-macos-26.0-10.0>

[10] Apple Developer Forums, DTS on FSKit offloaded I/O requiring a dev node and using dev-node offsets: <https://developer.apple.com/forums/thread/799283>

[11] Microsoft Learn mirror of Apple bindings, **FSPathURLResource**: <https://learn.microsoft.com/en-us/dotnet/api/fskit.fspathurlresource?view=net-macos-26.0-10.0>

[12] Apple Developer Forums, DTS on `FSPathURLResource` being intended for path-target / container-file style use cases: <https://developer.apple.com/forums/thread/799283>

[13] `hdiutil(1)` man page, including `-nomount` and the RAM-disk example: <https://manp.gs/mac/1/hdiutil>

[14] `hdiutil(1)` man page, **DEVICE SPECIAL FILES** section on `/dev/disk` vs `/dev/rdisk`: <https://manp.gs/mac/1/hdiutil>

[15] Apple Developer Forums, DTS note that the regular `FSVolumeReadWriteOperations` path had not been optimized much yet: <https://developer.apple.com/forums/thread/799283>
