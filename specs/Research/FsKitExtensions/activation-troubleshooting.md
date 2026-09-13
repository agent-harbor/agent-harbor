# FSKit Extension Activation Troubleshooting

**Date:** 2026-03-12
**Research Topic:** Diagnosing FSKit extension activation failures and registration management

## Problem Statement

The FSKit extension appears in System Settings under Login Items & Extensions, but activation fails immediately (toggle snaps back to inactive state). This document compiles research on troubleshooting this issue and managing extension registration.

---

## 1. Extension Registration Management

### 1.1 Viewing Current Registration

To see all registered FSKit modules:

```bash
pluginkit -m -vv -p com.apple.fskit.fsmodule
```

This will show:

- Bundle identifier
- Registration status
- Path to the extension
- Protocol conformance

**Source:** [pluginkit man page](https://keith.github.io/xcode-man-pages/pluginkit.8.html)

### 1.2 Withdrawing/Unregistering Extensions

There are two approaches to unregister extensions:

#### Option 1: Using systemextensionsctl (Requires SIP Disabled)

```bash
systemextensionsctl uninstall <TeamID> <BundleID>
```

**Important:** This command requires System Integrity Protection (SIP) to be disabled:

1. Reboot into recovery mode (hold Cmd+R during boot)
2. Open Terminal and run: `csrutil disable`
3. Reboot and run the uninstall command
4. After uninstallation, re-enable SIP: `csrutil enable` in recovery mode

After successful uninstallation:

- Extension shows as "terminated" in `systemextensionsctl list`
- Extension is fully removed after reboot

**Sources:**

- [Uninstalling macOS system extensions | Der Flounder](https://derflounder.wordpress.com/2020/09/01/uninstalling-macos-system-extensions/)
- [How to script the uninstallation of macOS System Extensions](https://grahamrpugh.com/2021/04/06/delete-system-extension-command-line.html)

#### Option 2: Using pluginkit (For Development)

PlugInKit manages registration via LaunchServices. While there's no direct "unregister" command, you can:

1. Check registration status:

   ```bash
   pluginkit -m -v -p com.apple.fskit.fsmodule
   ```

2. The extension can be removed by deleting the containing app bundle and restarting

**Sources:**

- [How PlugInKit enables app extensions – The Eclectic Light Company](https://eclecticlight.co/2025/04/16/how-pluginkit-enables-app-extensions/)
- [FSKit: macFUSE File System Extension registration issue](https://github.com/macfuse/macfuse/issues/1071)

### 1.3 Manual Registration

If the extension isn't auto-discovered, manually register it:

```bash
sudo pluginkit -v -a /path/to/YourApp.app/Contents/Extensions/YourExtension.appex/
```

The `-a` flag adds the plugin even if it's not normally eligible for automatic discovery.

**Source:** [FSKit: macFUSE registration issue](https://github.com/macfuse/macfuse/issues/1071)

---

## 2. Common Activation Failure Causes

### 2.1 Per-User Enablement

**Critical Finding:** FSKit module enable/disable settings are **per-user**. If you enable an FSKit module as one user, it shows as disabled for other users.

**Implication:** Each user must manually enable the extension in System Settings. There is no known method to enable FSKit modules globally.

**Source:** [macOS 15+: FSKit support · Issue #3583 · cryptomator/cryptomator](https://github.com/cryptomator/cryptomator/issues/3583)

### 2.2 Code Signing and Entitlements Issues

The toggle may snap back due to code signing validation failures. Common causes:

1. **Mismatched Entitlements:**
   - Entitlements in the app's signature must match the embedded provisioning profile
   - "Restricted entitlements" require provisioning profile allowlisting

2. **Deep Signing Issues:**
   - Avoid using `codesign --deep` flag (explicitly not recommended)
   - Sign extensions individually before signing the containing app

3. **Sandbox Entitlement:**
   - Removing the sandbox entitlement can prevent plugin loading with pluginkit

**Verification Command:**

```bash
codesign -dvvv /path/to/Extension.appex
```

Check that:

- Signature is valid
- Entitlements are present and correct
- No "restricted entitlements" errors

**Sources:**

- [Technical Note TN2318: Troubleshooting Failed Signature Verification](https://developer.apple.com/library/archive/technotes/tn2318/_index.html)
- [Code signature validation failed – Apple Developer Forums](https://developer.apple.com/forums/thread/656490)

### 2.3 Extension Discovery Issues

The system may find the extension during discovery but fail to load it:

- **fskit_agent** may find multiple modules
- **fskitd** may find fewer modules
- This mismatch can cause activation failures

**Source:** [FSKit module mount fails – Apple Developer Forums](https://developer.apple.com/forums/thread/788609)

---

## 3. System Logs for Debugging

### 3.1 Console.app Log Filtering

Open **Console.app** and filter by the following subsystems and processes:

#### Primary Filters

- **FSKit** - General FSKit framework activity
- **fskitd** - FSKit mount management daemon
- **diskarbitrationd** - Disk probing and mounting
- **pluginkit** - Plugin registration and discovery
- **lsd** - LaunchServices daemon (manages extension registration)

#### Example Log Sequence (Successful Activation)

```
diskarbitrationd: Probing disk with FSKit modules
fskitd: Accepting incoming connection
fskitd: Received entitlement information for extension
fskitd: Extension activated with mach port [port_info]
```

#### Example Log Sequence (Failed Activation)

```
diskarbitrationd: Probing disk with FSKit modules
fskitd: Accepting incoming connection
fskitd: Can't find the extension
```

**Sources:**

- [FSKit module mount fails – Apple Developer Forums](https://developer.apple.com/forums/thread/788609)
- [FSKITD(8) man page](https://keith.github.io/xcode-man-pages/fskitd.8.html)

### 3.2 Specific Log Messages to Look For

| Log Message                                               | Meaning                                         | Action                                   |
| --------------------------------------------------------- | ----------------------------------------------- | ---------------------------------------- |
| "Can't find the extension"                                | fskitd cannot locate the extension during probe | Verify registration with pluginkit       |
| "pluginsregistered" from lsd                              | Extension was registered                        | Good - registration succeeded            |
| "pluginsunregistered" from lsd                            | Extension was unregistered                      | May indicate removal or failure          |
| "Code has restricted entitlements, but validation failed" | Code signing issue                              | Check entitlements and provisioning      |
| "Extension appeared to be running but lacks permissions"  | fskitd permission issue                         | Check entitlements and security settings |

### 3.3 Additional Debugging Commands

1. **List all system extensions:**

   ```bash
   systemextensionsctl list
   ```

2. **Check fskitd status:**

   ```bash
   ps aux | grep fskitd
   ```

3. **Check for extension loading errors:**

   ```bash
   log show --predicate 'subsystem == "com.apple.fskit"' --last 5m
   ```

4. **Verify extension bundle structure:**
   ```bash
   ls -lR /path/to/App.app/Contents/Extensions/Extension.appex/
   ```

**Source:** [FSKit Implementation (macOS) | DeepWiki](<https://deepwiki.com/agent-harbor/agent-harbor/5.4-fskit-implementation-(macos)>)

---

## 4. Recommended Troubleshooting Workflow

### Step 1: Verify Registration

```bash
pluginkit -m -vv -p com.apple.fskit.fsmodule
```

Look for your extension in the output. If not present, proceed to manual registration.

### Step 2: Check Code Signing

```bash
codesign -dvvv /Applications/YourApp.app/Contents/Extensions/YourExtension.appex
```

Verify:

- Valid signature
- Correct entitlements
- No restricted entitlement errors

### Step 3: Monitor Activation in Console.app

1. Open Console.app
2. Filter for "FSKit OR fskitd OR diskarbitrationd"
3. Attempt to activate the extension in System Settings
4. Watch for error messages

### Step 4: Check Per-User Settings

Verify you're enabling the extension for the current user:

- System Settings → General → Login Items & Extensions
- Look under "File Providers" section

### Step 5: Try Removing and Re-adding

If registration seems stuck:

```bash
# Check current registration
systemextensionsctl list

# If SIP can be disabled, uninstall cleanly
# (Boot to recovery, csrutil disable, reboot)
systemextensionsctl uninstall <TeamID> <BundleID>
# (Re-enable SIP: boot to recovery, csrutil enable, reboot)

# Or simply delete the app and reinstall
rm -rf /Applications/YourApp.app
# Then reinstall fresh copy
```

### Step 6: Check for Conflicting Extensions

If another filesystem extension for the same protocol exists, it may block activation:

- Check for competing FSKit modules: `pluginkit -m -p com.apple.fskit.fsmodule`
- Disable or uninstall conflicting extensions

**Source:** [FSKit support · Issue #812 · openzfsonosx/zfs](https://github.com/openzfsonosx/zfs/issues/812)

---

## 5. Known Limitations

### 5.1 Interaction with Kernel Extensions (KEXTs)

If kernel extensions (kexts) already exist for the same filesystem type, third-party FSKit modules may be blocked from using DiskArbitration mechanisms. In such cases, `mount -F` becomes the only way to mount volumes via FSKit.

**Source:** [macOS 15+: FSKit support discussion](https://github.com/cryptomator/cryptomator/issues/3583)

### 5.2 Development vs Production Builds

Extensions built for development may have different signing requirements than production builds distributed via the App Store or notarization.

**Source:** [FSKit | Apple Developer Forums](https://developer.apple.com/forums/tags/fskit)

---

## 6. Additional Resources

### Official Documentation

- [FSKit | Apple Developer Documentation](https://developer.apple.com/documentation/fskit)
- [FSKit | Apple Developer Forums](https://developer.apple.com/forums/tags/fskit)

### Community Resources

- [KhaosT/FSKitSample - Example implementation](https://github.com/KhaosT/FSKitSample)
- [macFUSE FSKit support](https://github.com/macfuse/macfuse/issues/1071)
- [FSKitBridge - Connect macOS FSKit to Rust/C/Go/Python](https://github.com/debox-network/FSKitBridge)

### System Tools Documentation

- [systemextensionsctl(8) man page](https://leancrew.com/all-this/man/man8/systemextensionsctl.html)
- [pluginkit(8) man page](https://keith.github.io/xcode-man-pages/pluginkit.8.html)
- [fskitd(8) man page](https://keith.github.io/xcode-man-pages/fskitd.8.html)

---

## 7. Next Steps for Agent Harbor

Based on this research, here are recommended actions for diagnosing the Agent Harbor FSKit extension activation issue:

1. **Check Console.app logs** while attempting activation
   - Filter for: `FSKit OR fskitd OR diskarbitrationd OR pluginkit`
   - Look for "Can't find the extension" or code signing errors

2. **Verify registration status:**

   ```bash
   pluginkit -m -vv -p com.apple.fskit.fsmodule | grep -i agent
   ```

3. **Validate code signature:**

   ```bash
   codesign -dvvv "/Applications/Agent Harbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex"
   ```

4. **Check system extension status:**

   ```bash
   systemextensionsctl list | grep -i agent
   ```

5. **Review entitlements** in the extension's Info.plist and embedded provisioning profile

6. **Test with a fresh installation** after removing all traces of previous attempts

7. **Consider per-user enablement** - try enabling as the current user in System Settings

---

## Conclusion

FSKit extension activation failures most commonly result from:

1. **Code signing/entitlement validation issues**
2. **Per-user enablement requirements**
3. **Registration discovery problems**

The "toggle snaps back" behavior typically indicates the system detected a problem during activation validation. Console.app logs filtered for FSKit-related processes will provide the most specific diagnostic information.

To withdraw an existing registration attempt, use `systemextensionsctl uninstall` (requires disabling SIP) or delete the app bundle and reinstall fresh.
