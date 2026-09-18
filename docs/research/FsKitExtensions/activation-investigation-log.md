<!-- cspell:words exfat libexec swiftc fskitd diskarbitrationd LiveFS -->

# FSKit Extension Activation Investigation Log

## Date: 2026-03-17

## Problem

The AgentHarborFS FSKit extension appears in System Settings > General > Login Items & Extensions > File System Extensions, but toggling it on fails silently.

## Root Cause

Two separate issues prevent activation:

### 1. fskitd team ID filtering

When any process queries fskitd via XPC (using FSClient or directly), fskitd extracts the team ID from the caller's audit token and filters the results to only show extensions matching that team.

**Proof:** An ad-hoc signed binary running `FSClient.installedExtensions` sees only Apple's built-in extensions (exfat, msdos, ftp). The same binary re-signed with team ID `22N368X833` sees all 4 including AgentHarborFS.

**Why System Settings fails:** The enablement UI is handled by `FSKitModuleManagement.appex` (`com.apple.fskit.ModuleEnablement`), which is Apple-signed. When it queries fskitd, our extension is filtered out because there's no matching third-party team ID.

### 2. fskitd enablement requires a private Apple entitlement

The XPC method `setEnabledStateForIdentifier:newState:replyHandler:` on fskitd's Mach service (`com.apple.filesystems.fskitd`) is only exposed to clients with the `com.apple.private.LiveFS.connection` entitlement. Without it, fskitd logs `entitled 0` and rejects the method call with: "received a message or reply block that is not in the interface of the remote object".

Attempting to sign a binary with this entitlement fails at the kernel level:

```
AMFI: Code has restricted entitlements, but the validation of its code signature failed.
Unsatisfied Entitlements: com.apple.private.LiveFS.connection
ASP: Security policy would not allow process
```

## What Was Tried

### Approach 1: OSSystemExtensionManager (WRONG API)

The existing `activate-system-extension` binary uses `OSSystemExtensionManager.activationRequest()`. This is for Network Extensions, DriverKit, and Endpoint Security — NOT for FSKit/ExtensionKit extensions. This does nothing for FSKit.

### Approach 2: EXAppExtensionBrowserViewController

Created a proper `.app` bundle with a symlink to the extension in `Contents/Extensions/`. The browser view rendered at 1x0 pixels because `EXAppExtensionBrowserViewController` only shows extensions for the HOST app's CUSTOM extension points — not Apple-defined ones like `com.apple.fskit.fsmodule`.

### Approach 3: Direct XPC to fskit_agent

Connected to `com.apple.fskit.fskit_agent` Mach service and called `setEnabledState:newState:replyHandler:`. Connection immediately interrupted — fskit_agent rejects connections from unauthorized processes.

### Approach 4: Direct XPC to fskitd (without entitlement)

Connected to `com.apple.filesystems.fskitd` (which FSClient uses successfully). Called `setEnabledStateForIdentifier:newState:replyHandler:`. fskitd accepted the connection (`entitled 0`) but rejected the method: "not in the interface of the remote object". Different XPC interfaces are exposed based on entitlements.

### Approach 5: Direct XPC to fskitd (with private entitlement)

Signed binary with `com.apple.private.LiveFS.connection` entitlement. The kernel killed the binary before it could run: AMFI enforcement prevents private Apple entitlements without an Apple-provisioned profile.

### Approach 6: Direct plist modification (WORKS!)

Discovered that enablement state is stored in a user-writable plist:

```
~/Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist
```

**Solution:**

```bash
# Add bundle ID to the enabled modules array
plutil -insert 0 -string "com.agentharbor.AgentHarbor.AgentHarborFS" \
    ~/Library/Group\ Containers/group.com.apple.fskit.settings/enabledModules.plist

# Signal fskit_agent to reload (find PID first)
FSKIT_PID=$(launchctl list | grep fskit_agent | awk '{print $1}')
kill -HUP $FSKIT_PID
```

After this, `FSClient.installedExtensions` reports `isEnabled: true` for our extension.

## Key Technical Details

### FSKit architecture

- **fskitd** (`/usr/libexec/fskitd`): Mount management daemon, runs as root
- **fskit_agent** (`/usr/libexec/fskit_agent`): Per-user agent, manages extension enablement and launches FSModules
- **FSKitModuleManagement.appex** (`/System/Library/ExtensionKit/Extensions/`): System Settings UI for toggling extensions

### Enablement state storage

- **enabledModules.plist**: Array of enabled bundle IDs in `~/Library/Group Containers/group.com.apple.fskit.settings/`
- **probeOrder.plist**: Array of ALL known modules (enabled + disabled) in same directory

### XPC services

| Service                        | Accepts from | Entitlement required                                                           |
| ------------------------------ | ------------ | ------------------------------------------------------------------------------ |
| `com.apple.filesystems.fskitd` | Any process  | None (public: query only) / `com.apple.private.LiveFS.connection` (enablement) |
| `com.apple.fskit.fskit_agent`  | fskitd only  | Rejected all tested callers                                                    |

### Code signing and team ID

- fskitd filters FSClient results by caller's team ID
- Only processes signed with team `22N368X833` can see our extension
- FSKitModuleManagement.appex (Apple-signed, no third-party team) cannot see our extension

## Mount Investigation (also 2026-03-17)

After enabling the extension via plist hack, attempted to verify with an actual mount.

### Mount attempt: `mount -F -t AgentHarborFS`

```bash
mkfile -n 50m /tmp/agentharborfs.dmg
DISK=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount /tmp/agentharborfs.dmg | awk '{print $1}')
mount -F -t AgentHarborFS $DISK /tmp/agentharborfs_mount
# Error: "Filesystem AgentHarborFS does not support operation mount"
```

### Control experiment: Apple's msdos extension mounts fine

```bash
hdiutil create -size 50m -fs "MS-DOS FAT32" -volname TEST /tmp/fat32test.dmg
DISK=$(hdiutil attach -nomount /tmp/fat32test.dmg | awk '/disk[0-9]+s/ {print $1; exit}')
mount -F -t msdos $DISK /tmp/fat32_mount  # SUCCESS - shows "fskit" in mount options
```

### Root cause: DiskArbitration team ID filtering blocks probe

Detailed fskitd debug logs (`log stream --level debug --predicate 'process == "fskitd"'`) reveal a three-phase mount flow:

**Phase 1 — DiskArbitration probe (automatic on `hdiutil attach`):**

1. `diskarbitrationd` detects new disk device and triggers fskitd probe
2. fskitd calls `fskit_agent` → "Getting extensions" → "Got extensions"
3. Only Apple extensions returned (exfat, msdos) — ours is filtered out by team ID
4. fskitd probes each extension: opens block device, calls extension's `probeResource`, gets result
5. Neither Apple extension recognizes the empty disk → probe complete with no match

**Phase 2 — mount binary FSClient query:**

1. `mount -F -t AgentHarborFS` connects to fskitd as FSClient (`entitled 0`)
2. Calls `currentExtensionForShortName:auditToken:` → **successfully finds our extension!**
3. Name-based lookup does NOT apply team ID filtering (unlike "get all extensions")
4. But mount sees no successful probe result for our extension on this resource → fails

**Phase 3 — Error:**

The mount command reports "does not support operation mount" because:

- The extension exists (found by name) ✓
- But it was never probed on the resource (DiskArbitration excluded it) ✗
- Without a successful probe, mount won't attempt the actual mount operation

### What the `/sbin/mount` binary does

`/sbin/mount` links against two key frameworks:

- **FSKit.framework** (public) — `FSClient` for querying extensions
- **LiveFS.framework** (private) — `LiveFSMountClient` for mount operations

`LiveFSMountClient` API (discovered via ObjC runtime introspection):

```
+ newClient
- mountVolume:fileSystem:displayName:provider:domainError:on:how:options:auditToken:
- mountVolume:displayName:provider:domainError:on:how:options:
- mountVolume:displayName:provider:on:how:
- unmountVolume:how:
- mounts:
- allMounts:
```

### Attempted workaround: Team-signed LiveFS mount

Created a binary using `LiveFSMountClient` signed with team `22N368X833`:

```
fskitd log: "Incoming connection, entitled 0"
fskitd log: "ReallyMountVolume: returning Error Domain=NSPOSIXErrorDomain Code=1"
```

Failed with EPERM because `LiveFSMountClient.mountVolume` requires the `com.apple.private.LiveFS.connection` entitlement (or Apple platform binary status). Third-party binaries cannot obtain this entitlement.

### Attempted workaround: Direct mount(2) syscall from team-signed binary

```c
mount("AgentHarborFS", mountpoint, MNT_NODEV|MNT_NOSUID, &args);
// Error: ENODEV (errno 19) - "Operation not supported by device"
```

FSKit mounts don't go through the kernel's mount(2) system call. The mount command routes through fskitd via `LiveFSMountClient` XPC, and fskitd internally calls mount(2) with `MNT_EXT_FSKIT` extended flag.

### Contradictory requirements (showstopper)

| Requirement            | Apple's `mount` binary | Our team-signed binary |
| ---------------------- | ---------------------- | ---------------------- |
| LiveFS entitlement     | ✅ (platform binary)   | ❌ (AMFI blocked)      |
| Team ID sees extension | ❌ (Apple team)        | ✅ (team 22N368X833)   |

No single binary can satisfy both requirements simultaneously. This is a fundamental macOS bug in FSKit's third-party extension support.

## Conclusion

Three separate macOS bugs prevent third-party FSKit extensions from working:

1. **Enablement UI broken:** System Settings' `FSKitModuleManagement.appex` (Apple-signed) can't see third-party extensions due to team ID filtering in fskitd
   - **Workaround:** Direct plist modification + SIGHUP (works, no privileges needed)

2. **DiskArbitration probe broken:** `diskarbitrationd` (Apple-signed) triggers extension probing but team ID filtering excludes third-party extensions from the probe list
   - **No workaround found** — probe is an internal fskitd operation triggered by system daemons

3. **Mount broken:** Even with enablement working, `mount -F` relies on DiskArbitration's probe results and `LiveFSMountClient` requires a private Apple entitlement
   - **No workaround found** — contradictory team ID + entitlement requirements

**Status:** FSKit third-party extension mounting appears to be non-functional on macOS 15.4 (25D125). An Apple Feedback/Radar should be filed.

## Where to find system logs

```bash
# Real-time fskitd logs (most useful):
log stream --level debug --predicate 'process == "fskitd"' --style compact

# fskit_agent logs:
log stream --predicate 'process == "fskit_agent"' --style compact

# Historical logs:
/bin/bash -c 'log show --predicate "process == \"fskitd\"" --last 5m --style compact'

# Extension-specific (if it were launched):
log show --predicate 'subsystem == "com.agentharbor.AgentHarborFS"' --last 5m
```

Note: Many fskitd log values are redacted as `<private>`. To see them, install a logging profile or use `sudo log config --mode "level:debug" --subsystem com.apple.FSKit`.

## Verification

```swift
// Build with: swiftc -framework FSKit -parse-as-library
import FSKit; import Foundation
@main struct C { static func main() async {
    for e in (try? await FSClient.shared.installedExtensions) ?? [] {
        print("\(e.bundleIdentifier): enabled=\(e.isEnabled)")
    }
}}
```

Sign with team certificate: `codesign --sign "Apple Development: ..." binary`
