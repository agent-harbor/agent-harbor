# Playwright Development Guide for Agent Harbor

This guide explains how to work with Playwright in the Agent Harbor development environment. The setup is specifically tailored for NixOS/Nix environments and differs from standard Playwright installations.

## Quick Reference

**CRITICAL RULES:**

1. ⛔ **NEVER run `playwright install`** or `npx playwright install` - browsers are managed by Nix
2. ⛔ **NEVER update `@playwright/test` independently** - it must match the Nix playwright-driver version
3. ✅ **ALWAYS use exact versions** (not `^` or `~`) for Playwright packages in package.json
4. ✅ **ALWAYS check the devshell warning** when entering the development environment

## How Playwright Works in This Environment

### Standard Playwright Setup (NOT what we do)

In a typical project, developers run:

```bash
npm install @playwright/test
npx playwright install  # Downloads browsers to ~/.cache/ms-playwright
```

This approach doesn't work on NixOS because downloaded browsers expect system libraries in FHS paths that don't exist.

### Our Nix-Managed Setup

Instead, we:

1. Install browsers via `pkgs.playwright-driver.browsers` from nixpkgs
2. Set `PLAYWRIGHT_BROWSERS_PATH` to point to the Nix store
3. Configure Playwright to skip its own browser downloads
4. **Critically: Keep @playwright/test version in sync with playwright-driver**

## Environment Variables

When you enter the devshell, these are automatically configured:

```bash
# Browser location (Nix store path)
PLAYWRIGHT_BROWSERS_PATH=/nix/store/...-playwright-browsers

# Prevent Playwright from downloading browsers
PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true

# Node.js executable for Playwright
PLAYWRIGHT_NODEJS_PATH=/nix/store/...-nodejs/bin/node

# Platform-specific Chromium executable paths (auto-detected)
PLAYWRIGHT_CHROMIUM_EXECUTABLE=/nix/store/.../chromium-XXXX/chrome-.../chrome
PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH=<same as above>

# Chromium revision (dynamically detected)
PLAYWRIGHT_CHROMIUM_REVISION=1169  # Example - changes with nixpkgs updates
```

## Version Synchronization

### The Critical Problem

Playwright's JavaScript code is tightly coupled to specific browser binary versions. Each Playwright release expects a specific Chromium revision:

- Playwright 1.52.0 → Chromium revision 1169
- Playwright 1.54.2 → Chromium revision 1200
- Playwright 1.56.0 → Chromium revision 1234

If `@playwright/test` version doesn't match `playwright-driver.browsers` version, you'll get:

```
browserType.launch: Executable doesn't exist at /nix/store/.../chromium-1200/...
```

### Validation on Shell Entry

The devshell automatically validates versions when you enter:

```bash
$ nix develop
...
✅ Playwright version 1.52.0 (chromium revision: 1169)
```

Or if there's a mismatch:

```bash
⚠️  WARNING: Playwright version mismatch detected in webui/e2e-tests!
   Nix playwright-driver version: 1.52.0
   webui/e2e-tests @playwright/test version: 1.54.2
   This WILL cause 'browser not found' errors!
   Fix: Update webui/e2e-tests/package.json to use @playwright/test version 1.52.0
```

## Updating Dependencies

### When Running `nix flake update`

After updating the flake (which may update nixpkgs and thus playwright-driver):

#### Automated Method (Recommended)

Use the provided just targets to automatically synchronize versions:

```bash
# Sync versions and install dependencies
just sync-playwright-install

# Or just sync versions (without running yarn install)
just sync-playwright
```

The script will:

- Detect the current Nix playwright-driver version
- Update all package.json files to match
- Optionally run yarn install in the affected directories
- Show a summary of changes made

#### Manual Method

If you prefer to update manually:

1. **Check the new playwright-driver version:**

   ```bash
   nix eval nixpkgs#playwright-driver.version
   # Output: "1.52.0"
   ```

2. **Update ALL package.json files to match:**

   ```bash
   # webui/e2e-tests/package.json
   {
     "devDependencies": {
       "@playwright/test": "1.52.0"  # ← Must match nix version exactly
     },
     "dependencies": {
       "playwright": "1.52.0"  # ← Must match nix version exactly
     }
   }

   # electron-app/package.json
   {
     "devDependencies": {
       "@playwright/test": "1.52.0"  # ← Must match nix version exactly
     },
     "dependencies": {
       "playwright": "1.52.0"  # ← Must match nix version exactly
     }
   }
   ```

3. **Run yarn install:**

   ```bash
   cd webui/e2e-tests && yarn install
   cd ../../electron-app && yarn install
   ```

4. **Verify the fix:**
   ```bash
   exit  # Exit current shell
   nix develop  # Re-enter to see validation
   # Should show: ✅ Playwright version 1.52.0 (chromium revision: XXXX)
   ```

### When Updating Yarn Packages

If you're updating other dependencies:

1. **DO NOT update Playwright packages separately**
2. **If yarn wants to update @playwright/test, check Nix first:**
   ```bash
   nix eval nixpkgs#playwright-driver.version
   ```
3. **Only update @playwright/test if it matches the Nix version**

## Running Playwright Tests

### Standard Test Commands

These work as expected:

```bash
cd webui/e2e-tests
yarn test              # Run all tests
yarn test:headed       # Run with visible browser
yarn test:debug        # Run in debug mode
yarn test:ui           # Open Playwright UI
```

### What NOT to Do

❌ **Never run these commands:**

```bash
yarn playwright install          # Will try to download browsers
npx playwright install           # Will try to download browsers
playwright install               # Will try to download browsers
npm exec playwright install      # Will try to download browsers
```

These commands bypass the Nix-managed browsers and will create inconsistencies.

## Troubleshooting

### Error: "Executable doesn't exist at .../chromium-XXXX/"

**Cause:** Version mismatch between @playwright/test and playwright-driver

**Solution:**

1. Check versions: `nix eval nixpkgs#playwright-driver.version`
2. Update package.json to match exactly
3. Run `yarn install`
4. Re-enter devshell to verify

### Error: "Host system is missing dependencies"

**Cause:** `PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS` not set

**Solution:** This should be automatic in the devshell. If not:

```bash
export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true
```

### Error: "Could not detect Chromium revision"

**Cause:** playwright-driver.browsers not built or not in PATH

**Solution:**

```bash
# Ensure you're in the nix devshell
nix develop

# Verify the path exists
ls -la $PLAYWRIGHT_BROWSERS_PATH/
```

### Playwright Tests Fail After Flake Update

**Likely Cause:** Playwright version changed in nixpkgs but package.json wasn't updated

**Solution:** Follow "When Running `nix flake update`" steps above

## Developer Workflow

### For Human Developers

1. Enter devshell: `nix develop`
2. Check for warnings about version mismatches
3. If warned, run: `just sync-playwright-install`
4. Exit and re-enter devshell to verify
5. Write and run tests normally

### Quick Commands

```bash
# Synchronize Playwright versions (after nix flake update)
just sync-playwright-install

# Or sync without installing dependencies
just sync-playwright

# Check if versions are in sync
nix develop  # Will show warning if mismatched
```

### For AI Agents

When working with Playwright in this codebase:

1. **NEVER suggest running `playwright install`** - browsers are managed by Nix
2. **ALWAYS check package.json versions match the warning** when entering shell
3. **If tests fail with "browser not found":**
   - Run `just sync-playwright-install` to auto-fix version mismatches
   - Or manually: Check `nix eval nixpkgs#playwright-driver.version` and update package.json files
4. **When updating dependencies:**
   - After `nix flake update`, always run `just sync-playwright-install`
   - This automatically synchronizes all package.json files with the Nix version
5. **Preferred workflow for version fixes:**
   - Use `just sync-playwright-install` (automated, reliable)
   - Only fall back to manual updates if the just command is unavailable

## Technical Implementation Details

### Dynamic Chromium Revision Detection

The devshell dynamically detects the Chromium revision at runtime:

```nix
detectChromiumRevision = ''
  # Detect chromium revision dynamically from playwright-driver.browsers directory
  CHROMIUM_DIR=$(ls -d ${pkgs.playwright-driver.browsers}/chromium-* 2>/dev/null | head -1)
  if [ -z "$CHROMIUM_DIR" ]; then
    echo "WARNING: Could not detect Chromium revision in playwright-driver.browsers" >&2
    return 1
  fi
  CHROMIUM_REV=$(basename "$CHROMIUM_DIR" | sed 's/chromium-//')
  export PLAYWRIGHT_CHROMIUM_REVISION="$CHROMIUM_REV"
'';
```

This eliminates hardcoded revision numbers (like `chromium-1200`) that become stale during updates.

### Version Validation Logic

The validation function checks each package.json:

```bash
validate_playwright_version() {
  local pkg_json="$1"
  local pkg_name="$2"

  if [ ! -f "$pkg_json" ]; then
    return 0
  fi

  # Extract @playwright/test version from package.json
  local yarn_version=$(grep -o '"@playwright/test":[[:space:]]*"[^^~]*[0-9.]*"' "$pkg_json" | grep -o '[0-9][0-9.]*' | head -1)

  if [ -n "$yarn_version" ] && [ "$yarn_version" != "$PLAYWRIGHT_NIX_VERSION" ]; then
    echo "⚠️  WARNING: Playwright version mismatch detected in $pkg_name!" >&2
    # ... more warning details ...
    return 1
  fi
}
```

### Files Involved

Key files in the Playwright setup:

- `flake.nix` - Top-level documentation about version management
- `nix/devshell.nix` - Environment setup, validation logic, dynamic revision detection
- `nix/package-sets/tools.nix` - Playwright tools including claude-with-playwright wrapper
- `webui/e2e-tests/package.json` - E2E test suite Playwright version
- `electron-app/package.json` - Electron app Playwright version

## Additional Resources

- [NixOS Wiki: Playwright](https://wiki.nixos.org/wiki/Playwright)
- [specs/Research/Using-Playwright-with-Nix.md](../specs/Research/Using-Playwright-with-Nix.md) - Detailed research notes
- [Playwright Documentation](https://playwright.dev/) - Official docs (but note: installation differs in our setup)

## Summary

The key principle: **Playwright versions in package.json must exactly match the playwright-driver version from nixpkgs**. The devshell automatically validates this and will warn you if versions drift.

**Automated Synchronization**: Use `just sync-playwright-install` after updating dependencies to automatically synchronize all package.json files with the Nix version. This eliminates manual updates and ensures consistency.

**Manual Updates**: If you prefer manual control, the devshell validation will guide you with clear instructions on which files need updating and what versions to use.
