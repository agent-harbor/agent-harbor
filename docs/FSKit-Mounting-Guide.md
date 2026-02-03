# FSKit Mounting Guide for AgentFS

## Overview

This guide documents how to mount and test the AgentFS FSKit extension on macOS 15.4+.

## Current State

The AgentFS FSKit extension is **fully implemented** with all required FSKit operations:

### ✅ Implemented Components

1. **AgentFsUnary** (FSUnaryFileSystemOperations):
   - `probeResource()` - Identifies AgentFS filesystems
   - `loadResource()` - Initializes AgentFS core and creates volume
   - `unloadResource()` - Cleans up resources
   - `didFinishLoading()` - Post-load callback

2. **AgentFsVolume** (FSVolume.Operations):
   - `activate()` / `deactivate()` - Volume lifecycle
   - `mount()` / `unmount()` - Mount operations
   - `synchronize()` - Sync operations
   - `supportedVolumeCapabilities` - Capability reporting
   - `volumeStatistics` - Stats reporting (integrated with AgentFS core)
   - File/directory operations (create, lookup, remove, rename, reclaim)
   - Symlink operations (create, read)
   - Attribute operations (get, set)
   - Directory enumeration

3. **AgentFsVolume** (Optional operations):
   - `FSVolume.PathConfOperations` - Path configuration limits
   - `FSVolume.OpenCloseOperations` - File handle management
   - `FSVolume.ReadWriteOperations` - File I/O
   - `FSVolume.XattrOperations` - Extended attributes

4. **Extension Registration**:
   - Info.plist with correct ExtensionKit format
   - FSName and FSShortName properly configured
   - Entitlements for FSKit module capability
   - Code signing with provisioning profile

### ✅ Build Automation

Complete terminal-based build automation:

- `just build-agentfs-extension-debug` - Build extension
- `just build-agent-harbor` - Build app with embedded extension
- `just install-agent-harbor` - Install to /Applications
- Extension properly embedded in `Contents/Extensions/`

## FSKit Mounting Requirements

### Block Device Requirement

**Current FSKit limitation**: All FSKit filesystems require a block device to mount, even in-memory filesystems like AgentFS.

From Apple Developer Forums:

- `/sbin/mount` is the primary mounting interface
- DiskArbitration uses `posix_spawn` to run `/sbin/mount` internally
- Programmatic mounting API for sandboxed apps is under development
- FSPathURLResource exists but limited support for non-block-device mounting

### Why AgentFS Needs a Block Device

AgentFS is an **in-memory filesystem** that doesn't use the block device content:

- The block device is only used by FSKit for resource identification
- AgentFS stores all data in memory, not on the device
- The `probeResource()` implementation accepts any resource type
- Actual filesystem operations use the Rust core's in-memory storage

This is a **temporary workaround** until Apple provides proper support for mounting user-space filesystems without block devices.

## Mounting AgentFS

### Prerequisites

1. **Build and Install**:

   ```bash
   just install-agent-harbor
   ```

2. **Activate Extension**:
   - System Settings → General → Login Items & Extensions → File System Extensions
   - Enable "AgentHarborFS"

3. **Verify Activation**:

   ```bash
   pluginkit -m -p com.apple.fskit.fsmodule
   # Should show: com.agentharbor.AgentHarbor.AgentHarborFS
   ```

4. **Enable Developer Mode** (One-time, for development):

   ```bash
   sudo systemextensionsctl developer on
   ```

   Developer mode allows the system to automatically pick up new builds without:
   - Requiring version number changes
   - Needing manual re-activation in System Settings
   - Requiring extension process restart (in most cases)

   **This is critical for the development workflow!** Without developer mode, you'd need to increment the version string and re-activate manually after every rebuild.

### Development Workflow: Rebuilding and Testing

When you make code changes to the FSKit extension:

1. **Rebuild and reinstall**:

   ```bash
   just install-agent-harbor
   ```

   This script automatically:
   - Builds the extension
   - Kills any running AgentHarbor app process
   - Copies to /Applications
   - Launches the app

2. **Extension reload** (automatic with developer mode):
   - With `systemextensionsctl developer on` enabled, the system automatically picks up the new extension binary
   - The next mount operation will use the updated extension code
   - **No manual re-activation needed!**

3. **If extension seems cached** (rare):

   ```bash
   # Kill any running extension process
   pkill -9 -f AgentFSKitExtension

   # Or force full extension reload
   sudo systemextensionsctl reset  # Removes ALL extensions, use carefully
   just install-agent-harbor        # Reinstall
   ```

4. **Verify new build is active**:

   ```bash
   # Check extension status
   systemextensionsctl list | grep AgentHarbor

   # Should show "activated enabled"
   ```

**Note**: Developer mode skips the version check, so you can deploy multiple builds with the same version string during development. This is documented in `specs/Research/AgentFS/Testing-an-FSKit-System-Extension-in-CI.md`.

### Manual Mounting

```bash
# 1. Create dummy block device (50MB)
mkfile -n 50m /tmp/agentfs.dmg
DISK=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount /tmp/agentfs.dmg | awk '{print $1}')

# 2. Create mount point
mkdir /tmp/agentfs_mount

# 3. Mount with FSKit
mount -F -t AgentHarborFS $DISK /tmp/agentfs_mount

# 4. Use the filesystem
ls /tmp/agentfs_mount
mkdir /tmp/agentfs_mount/test
echo "Hello AgentFS!" > /tmp/agentfs_mount/test/file.txt
cat /tmp/agentfs_mount/test/file.txt

# 5. Unmount and cleanup
umount /tmp/agentfs_mount
hdiutil detach $DISK
rm /tmp/agentfs.dmg
rmdir /tmp/agentfs_mount
```

### Automated Testing

Run the complete integration test:

```bash
just test-fskit-basic-mount
```

Or directly:

```bash
./tests/fskit/test_basic_mount.sh
```

The test performs:

- Extension verification
- Dummy device creation
- Mount/unmount lifecycle
- Basic filesystem operations (mkdir, create file, write, read, delete)
- Filesystem statistics
- Full cleanup

## Troubleshooting

### Extension Not Activated

**Error**: `❌ ERROR: AgentFS FSKit extension is not activated`

**Solution**: Activate in System Settings → General → Login Items & Extensions

### Mount Fails: "Operation not permitted"

**Causes**:

1. Extension not properly code-signed
2. Extension not in /Applications
3. Missing entitlements

**Verification**:

```bash
# Check app location
ls -l /Applications/AgentHarbor.app

# Check extension location
ls -l /Applications/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex

# Verify code signing
codesign -dv /Applications/AgentHarbor.app
codesign -dv /Applications/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex
```

**Solution**: Rebuild and reinstall

```bash
just install-agent-harbor
```

### Mount Fails: "Invalid file system"

**Causes**:

1. FSName/FSShortName mismatch
2. Extension not implementing required operations
3. AgentFS core initialization failure

**Verification**:

```bash
# Check extension Info.plist
plutil -p /Applications/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex/Contents/Info.plist | grep -A1 FSName

# Check logs
log show --predicate 'subsystem == "com.agentfs.AgentFSKitExtension"' --last 5m
```

**Expected in Info.plist**:

```xml
<key>FSName</key>
<string>AgentHarborFS</string>
<key>FSShortName</key>
<string>AgentHarborFS</string>
```

### Filesystem Operations Fail After Mount

**Symptoms**: Mount succeeds but mkdir, touch, etc. fail

**Diagnosis**:

```bash
# Check if AgentFS core initialized
log show --predicate 'subsystem == "com.agentfs.AgentFSKitExtension"' --last 5m | grep "core initialized"

# Try operation manually
mkdir /tmp/agentfs_mount/test
# Check error in Console.app or logs
```

**Common Issues**:

1. AgentFS core creation failed → Check unified Rust library
2. FFI bindings incorrect → Verify function signatures match
3. Process registration failed → Check af_register_process implementation

## Debugging

### View Extension Logs

```bash
# Last 5 minutes
log show --predicate 'subsystem == "com.agentfs.AgentFSKitExtension"' --last 5m

# Follow live logs
log stream --predicate 'subsystem == "com.agentfs.AgentFSKitExtension"'

# Verbose logs with debug level
log stream --level debug --predicate 'subsystem == "com.agentfs.AgentFSKitExtension"'
```

### View FSKit Daemon Logs

```bash
# fskitd is the FSKit system daemon
log show --predicate 'process == "fskitd"' --last 5m
log stream --predicate 'process == "fskitd"'
```

### Check Extension Status

```bash
# List all FSKit extensions
pluginkit -m -p com.apple.fskit.fsmodule

# Check if our extension is loaded
pluginkit -m -p com.apple.fskit.fsmodule | grep AgentHarborFS

# Force extension refresh
pluginkit -a /Applications/AgentHarbor.app/Contents/Extensions/AgentFSKitExtension.appex
pluginkit -e use -i com.agentharbor.AgentHarbor.AgentHarborFS
```

## Architecture Notes

### How AgentFS Works with FSKit

1. **Extension Loading**:
   - macOS loads AgentFSKitExtension.appex when mount is requested
   - `probeResource()` called to verify resource is usable
   - `loadResource()` creates AgentFS core and FSVolume

2. **Mount Process**:
   - FSKit calls `activate()` to get root directory
   - FSKit calls `mount()` to complete mounting
   - Filesystem is now accessible at mount point

3. **Filesystem Operations**:
   - All operations go through FSKit → AgentFsVolume → AgentFS core (Rust)
   - Process registration tracks which PID is accessing files
   - File handles managed by handle state queue

4. **Unmount Process**:
   - FSKit calls `unmount()` when user unmounts
   - FSKit calls `deactivate()` to cleanup volume
   - `unloadResource()` destroys AgentFS core

### Memory Layout

```
AgentHarbor.app
├── Contents/
│   ├── MacOS/
│   │   └── AgentHarbor (Swift executable)
│   ├── Extensions/
│   │   └── AgentFSKitExtension.appex
│   │       ├── Contents/
│   │       │   ├── MacOS/
│   │       │   │   └── AgentFSKitExtension (Swift executable)
│   │       │   └── Info.plist (FSKit metadata)
│   │       └── (embedded in extension process)
│   │           └── libagentfs_fskit_unified.a (Rust core)
│   └── Info.plist (App metadata)
```

### Process Architecture

```
User Process
    ↓ (VFS syscalls: open, read, write, etc.)
macOS Kernel VFS Layer
    ↓ (FSKit kernel interface)
fskitd (FSKit daemon)
    ↓ (XPC to extension)
AgentFSKitExtension process
    ↓ (Swift → Rust FFI)
AgentFS Core (Rust)
    ↓ (In-memory B-tree, COW, branches)
Memory Storage
```

## Known Limitations

1. **Block Device Required**: FSKit requires a block device even for in-memory filesystems
2. **No Sudo-less Mounting**: Regular users may need sudo for mount operations
3. **Sandboxing**: Programmatic mounting from sandboxed apps limited
4. **No FSClient Mount API**: Must use `/sbin/mount` command-line tool
5. **Extension Location**: Must be in /Applications for activation

## Future Improvements

1. **FSKit API Enhancement**: Apple is working on proper mount API for sandboxed apps
2. **FSPathURLResource**: Better support for non-block-device resources
3. **Programmatic Mounting**: FSClient mount API when available
4. **Helper Tool**: Consider privileged helper tool for sudo-less mounting

## References

- [FSKit Documentation](https://developer.apple.com/documentation/fskit)
- [FSKit Apple Developer Forums](https://developer.apple.com/forums/tags/fskit)
- [Mounting FSKit with FSPathURLResource](https://developer.apple.com/forums/thread/799283)
- [FSKit module mount fails](https://developer.apple.com/forums/thread/788609)
- [FSKit Sample Code](https://github.com/KhaosT/FSKitSample)
- [macFUSE FSKITD Manual](https://keith.github.io/xcode-man-pages/fskitd.8.html)

## Testing

See [tests/fskit/README.md](../tests/fskit/README.md) for detailed testing documentation.

Quick test:

```bash
just test-fskit-basic-mount
```
