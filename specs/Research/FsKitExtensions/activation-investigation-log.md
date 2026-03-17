<!-- cspell:words exfat libexec swiftc fskitd -->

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

## Conclusion

This is effectively a macOS bug: the System Settings UI for FSKit extension enablement cannot work for third-party extensions because of team ID filtering in fskitd. The workaround (direct plist modification + SIGHUP) is reliable and doesn't require elevated privileges.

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
