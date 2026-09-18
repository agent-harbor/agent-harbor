# AH CLI: System Configuration (ah system)

[← Back to CLI Overview](README.md)

---

### 24) System Configuration (`ah system`)

Platform-level system configuration. These commands operate on the host
operating system and the AgentHarborFS FSKit extension; on non-macOS platforms
the FSKit-related subcommands return an error.

#### ah system enable-extensions

```text
ah system enable-extensions

DESCRIPTION
  Enable platform-specific system extensions. On macOS 15.4+ this kicks
  fskit_agent so it picks up the AgentHarborFS FSKit extension installed in
  /Applications. Idempotent. On other platforms this is a no-op.

EXIT CODES
  0   Extension enabled (or was already enabled).
  1   Failed to enable the extension.
```

#### ah system create-fskit-image

```text
ah system create-fskit-image [OPTIONS] --capacity-mb <MB> <PATH>

DESCRIPTION
  Create a sparse FSKit backing image at PATH (`mkfile -n`). When
  `--backstore in-memory` is passed, also write the on-disk magic marker
  that the FSKit extension reads at `loadResource` time to opt the mount
  out of kernel-offloaded I/O — without the marker, FSKit routes all I/O
  through `blockmapFile` into the DeviceAllocator, which defeats the
  in-memory backstore entirely. The marker bytes are defined by
  `agentharborfs::modes::FSKIT_INMEMORY_BACKSTORE_MARKER` in Rust and the
  matching `inMemoryBackstoreMarker` constant in the Swift extension; the
  two MUST stay in sync.

  Idempotent: if PATH already exists, the file is left in place and (for
  `--backstore in-memory`) only the marker is rewritten. Resizing an
  existing image is out of scope — remove it first if you need a
  different capacity.

OPTIONS
  --capacity-mb <MB>            Capacity in megabytes. The file is sparse,
                                so actual disk usage is negligible until
                                blocks are written.
  --backstore <BACKSTORE>       `default` (kernel-offloaded I/O via
                                DeviceAllocator/BumpAllocator, used by
                                production) or `in-memory` (user-space
                                ReadWriteOperations, content lives in
                                process memory). Default: `default`.

ARGUMENTS
  PATH                          Output path for the sparse backing image.

PLATFORM
  macOS only.
```

#### ah system mount-fskit-image

```text
ah system mount-fskit-image [OPTIONS] --image <PATH> --mount-point <PATH>

DESCRIPTION
  Attach an FSKit backing image as a raw block device (`hdiutil attach`)
  and mount it via `mount -F -t AgentHarborFS`. Idempotent: if the mount
  point is already mounted, no work is done.

  On the first mount attempt after deploying a new extension, `mount -F`
  may fail because `fskit_agent` still has a stale extension cache. This
  command sends `SIGHUP` to `fskit_agent` and retries once before giving
  up. On any failure the partially-attached device is detached so the
  next invocation starts clean.

OPTIONS
  --image <PATH>                Path to a sparse FSKit backing image.
  --mount-point <PATH>          Mount point. Created if it doesn't exist.
  --device-file <PATH>          Optional file to receive the resulting
                                device path (e.g. `/dev/disk7`) so a
                                subsequent `unmount-fskit` can detach it.

PLATFORM
  macOS only.
```

#### ah system unmount-fskit

```text
ah system unmount-fskit [OPTIONS] --mount-point <PATH>

DESCRIPTION
  Tear down an FSKit volume. Runs `umount` (with `-f` fallback), then —
  if `--device-file` is provided and exists — reads the device path,
  detaches it via `hdiutil detach`, and removes the device file. With
  `--remove-image PATH` the backing image at PATH is also deleted.
  Idempotent in every direction: a missing mount, missing device, or
  missing image is treated as success.

OPTIONS
  --mount-point <PATH>          Mount point to unmount.
  --device-file <PATH>          File written by a previous `mount-fskit-image`
                                run; consumed (read + removed) here.
  --remove-image <PATH>         Also delete the backing image after detach.

PLATFORM
  macOS only.
```

#### ah system configure-fskit-backstore

```text
ah system configure-fskit-backstore [OPTIONS] --capacity-mb <MB> <MOUNT_POINT>

DESCRIPTION
  Switch an already-mounted FSKit volume to the BumpAllocator backstore
  by writing the `user.afs.backstore` xattr that the FSKit extension
  reads in `setXattr`. Uses "capacity" mode: the extension allocates an
  internal temp file of `--capacity-mb` megabytes (sandbox-safe — the
  extension can't open device paths by name from inside its sandbox).

OPTIONS
  --capacity-mb <MB>            BumpAllocator capacity, in megabytes.
  --block-size <BYTES>          Block alignment (default: 4096).

ARGUMENTS
  MOUNT_POINT                   Mount point of an FSKit volume.

PLATFORM
  macOS only.
```

#### Test-filesystem orchestration

`scripts/create-test-filesystems.sh` and `scripts/cleanup-test-filesystems.sh`
use these commands exclusively to set up and tear down the persistent
FSKit InMemory and BumpAllocator mounts under `~/.cache/agent-harbor/`.
The shell never invokes `mkfile`, `hdiutil`, `mount -F`, or `xattr`
directly — every FSKit-format detail (the magic marker, the xattr
schema, the `mount -F` retry on stale extension cache) lives behind the
`ah system` subcommands so the same logic ships to end users.



---
[← Back to CLI Overview](README.md)
