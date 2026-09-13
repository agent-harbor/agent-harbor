# AgentHarborFS FSKit Integration Tests

This directory contains integration tests for the AgentHarborFS FSKit extension on macOS 15.4+.

## Prerequisites

1. **Build and Install**: The AgentHarbor app with FSKit extension must be built and installed to `/Applications`

   ```bash
   just install-agent-harbor
   ```

2. **Extension Activation**: The FSKit extension must be activated in System Settings
   - Go to: **System Settings → General → Login Items & Extensions → File System Extensions**
   - Enable: **AgentHarborFS**
   - Verify activation: `pluginkit -m -p com.apple.fskit.fsmodule`

## Running Tests

### Basic Mount Test

Tests the complete lifecycle of mounting, using, and unmounting an AgentHarborFS filesystem:

```bash
./test_basic_mount.sh
```

Or via justfile:

```bash
just test-fskit-basic-mount
```

### What the Test Does

1. **Verification**: Confirms the FSKit extension is activated
2. **Setup**: Creates a dummy disk image and attaches it as a raw block device
3. **Mount**: Mounts AgentHarborFS on the block device
4. **Operations**: Tests basic filesystem operations:
   - Create directory
   - Create file
   - Write content
   - Read content
   - List directory
   - Get file stats
   - Delete file
   - Delete directory
5. **Statistics**: Retrieves filesystem statistics
6. **Cleanup**: Unmounts filesystem and cleans up resources

### Test Output

- **Minimal on success**: Only summary information is printed
- **Full log on failure**: Complete test log path and size are shown
- **Log location**: `/tmp/agentharborfs_fskit_test_<timestamp>.log`

Each test creates a unique log file to avoid conflicts and preserve full test output for debugging.

## Understanding Test Results

### Success

```
✅ Test completed successfully!
Full log available at: /tmp/agentharborfs_fskit_test_1234567890.log
```

### Failure

```
❌ Test failed with exit code 1
Full log available at: /tmp/agentharborfs_fskit_test_1234567890.log
Log size: 123 lines
```

When a test fails, check the log file for detailed error messages and system logs.

## Common Issues

### Extension Not Activated

**Error**: `❌ ERROR: AgentHarborFS FSKit extension is not activated`

**Solution**: Activate the extension in System Settings (see Prerequisites)

### Permission Denied

**Error**: `mount: Operation not permitted`

**Causes**:

- Extension not properly signed
- Missing entitlements
- Security & Privacy settings blocking extension

**Solutions**:

1. Verify code signing: `codesign -dv /Applications/AgentHarbor.app`
2. Check extension location: Extension must be in `/Applications/AgentHarbor.app/Contents/Extensions/`
3. Restart the system extension: Kill and relaunch AgentHarbor app

### Mount Fails with "invalid file system"

**Error**: `mount: Invalid file system`

**Causes**:

- FSName/FSShortName mismatch in Info.plist
- Extension not implementing required FSVolume operations
- FSKit daemon (fskitd) issues

**Solutions**:

1. Verify Info.plist contains:
   ```xml
   <key>FSName</key>
   <string>AgentHarborFS</string>
   <key>FSShortName</key>
   <string>AgentHarborFS</string>
   ```
2. Check system logs: `log show --predicate 'subsystem == "com.agentharbor.AgentHarborFS"' --last 5m`
3. Check fskitd logs: `log show --predicate 'process == "fskitd"' --last 5m`

### Filesystem Operations Fail

**Error**: Operations like mkdir, touch, read fail after successful mount

**Causes**:

- FSVolume operations not properly implemented
- AgentHarborFS core initialization failed
- File handle management issues

**Solutions**:

1. Check extension logs for errors during operations
2. Verify AgentHarborFS core is initialized: Look for "AgentHarborFS core initialized successfully" in logs
3. Test operations manually: `mkdir /tmp/AgentHarborFS_Test_*/test` to see detailed errors

## Debugging

### View Extension Logs

```bash
# Last 5 minutes
log show --predicate 'subsystem == "com.agentharbor.AgentHarborFS"' --last 5m

# Follow live logs
log stream --predicate 'subsystem == "com.agentharbor.AgentHarborFS"'
```

### View FSKit Daemon Logs

```bash
log show --predicate 'process == "fskitd"' --last 5m
```

### Check Extension Status

```bash
# List all FSKit extensions
pluginkit -m -p com.apple.fskit.fsmodule

# Verify our extension
pluginkit -m -p com.apple.fskit.fsmodule | grep AgentHarborFS
```

### Manual Testing

You can manually test mounting by following the test steps:

```bash
# 1. Create dummy image
mkfile -n 50m /tmp/test.dmg

# 2. Attach as raw disk
DISK=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount /tmp/test.dmg | awk '{print $1}')

# 3. Create mount point
mkdir /tmp/test_mount

# 4. Mount with FSKit
mount -F -t AgentHarborFS $DISK /tmp/test_mount

# 5. Test operations
ls /tmp/test_mount
mkdir /tmp/test_mount/test
echo "hello" > /tmp/test_mount/test/file.txt
cat /tmp/test_mount/test/file.txt

# 6. Cleanup
umount /tmp/test_mount
hdiutil detach $DISK
rm /tmp/test.dmg
rmdir /tmp/test_mount
```

## Known Limitations

1. **Block Device Required**: FSKit currently requires a block device for mounting, even for in-memory filesystems like AgentHarborFS. The framework does not yet support mounting without a backing device.

2. **Sandboxing**: Programmatic mounting from sandboxed applications is limited. The `mount` command-line tool is currently the primary method.

3. **Root Privileges**: Some operations may require sudo depending on system configuration and disk arbitration settings.

## References

- [FSKit Documentation](https://developer.apple.com/documentation/fskit)
- [FSKit Apple Developer Forums](https://developer.apple.com/forums/tags/fskit)
- [FSKit Sample Code](https://github.com/KhaosT/FSKitSample)
- [Mounting FSKit with FSPathURLResource](https://developer.apple.com/forums/thread/799283)
- [FSKit module mount fails with permission error](https://developer.apple.com/forums/thread/788609)
