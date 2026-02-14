# Ask-Expert Troubleshooting Guide

This guide helps you diagnose and resolve common authentication and session issues when using the `ah agent ask-expert` command.

## Table of Contents

- [Overview](#overview)
- [Quick Diagnostics](#quick-diagnostics)
- [Common Error Messages](#common-error-messages)
- [Browser Profile Issues](#browser-profile-issues)
- [Authentication Problems](#authentication-problems)
- [Session Management](#session-management)
- [Service-Specific Notes](#service-specific-notes)
- [Advanced Troubleshooting](#advanced-troubleshooting)
  - [Using Alternative Browser Executable](#using-alternative-browser-executable)
    - [Supported Browsers](#supported-browsers)
    - [Version Requirements](#version-requirements)
    - [Finding Browser Executables](#finding-browser-executables)
    - [Profile Path Structure](#profile-path-structure)
    - [Anti-Detection Configuration](#anti-detection-configuration)
    - [Troubleshooting Browser Executable Issues](#troubleshooting-browser-executable-issues)
  - [Debug Mode](#debug-mode)
  - [Configuration Precedence Reference](#configuration-precedence-reference)
- [Getting Help](#getting-help)

## Overview

The `ah agent ask-expert` command uses browser automation with authenticated browser profiles to access AI chat services. Authentication issues typically fall into these categories:

1. **Profile Issues**: Missing, corrupted, or misconfigured browser profiles
2. **Session Issues**: Expired sessions, invalid cookies, or cleared authentication state
3. **Service Issues**: CAPTCHAs, rate limiting, or service-side changes
4. **Environment Issues**: Missing dependencies or incorrect configuration

## Quick Diagnostics

Run these checks to quickly identify the problem:

```bash
# 1. Check if the Electron app is installed
which ah && ah --version

# 2. Verify your browser profile exists
ls -la ~/Library/Application\ Support/agent-browser-profiles/default/
# On Linux: ls -la ~/.local/share/agent-browser-profiles/default/

# 3. Check profile metadata
cat ~/Library/Application\ Support/agent-browser-profiles/default/metadata.json
# On Linux: cat ~/.local/share/agent-browser-profiles/default/metadata.json

# 4. Test with verbose output
echo "Hello" | ah agent ask-expert --service chatgpt --stream 2>&1
```

## Common Error Messages

### "Could not find Electron binary"

**Full Error:**

```
Could not find Electron binary. Is the Agent Harbor GUI installed?
```

**Cause:** The Agent Harbor desktop application is not installed or not in PATH.

**Solution:**

1. Install the Agent Harbor GUI application
2. Verify installation:
   ```bash
   # The Electron binary should be at:
   # macOS: /Applications/Agent Harbor.app/Contents/MacOS/Agent Harbor
   # Linux: Check your package manager's installation location
   ```
3. If using a custom installation path, ensure it is in your PATH

### "Profile directory not found"

**Full Error:**

```
profile directory not found: /path/to/profiles/default
```

**Cause:** The specified browser profile does not exist.

**Solution:**

1. Create a new profile:
   ```bash
   ah agent setup-browser-profile default
   ```
2. Or specify an existing profile:
   ```bash
   echo "..." | ah agent ask-expert --browser-profile my-existing-profile
   ```
3. Check available profiles:
   ```bash
   ls ~/Library/Application\ Support/agent-browser-profiles/
   # On Linux: ls ~/.local/share/agent-browser-profiles/
   ```

### "Not authenticated with [service]"

**Full Error:**

```
Not authenticated with claude. Please login first.
```

**Cause:** The browser profile does not have an active authenticated session for the requested service.

**Solution:**

1. Open the browser profile and log in manually:
   ```bash
   npx tsx scripts/launch-profile-browser.ts --profile default https://claude.ai
   ```
2. Complete the login flow in the browser window
3. Close the browser when done (sessions are saved automatically)
4. Retry the ask-expert command

### "Session expired"

**Full Error:**

```
Session expired for chatgpt
```

**Cause:** Your authentication session with the service has expired.

**Solution:**

1. Re-authenticate by opening the profile browser:
   ```bash
   npx tsx scripts/launch-profile-browser.ts --profile default https://chatgpt.com
   ```
2. The service may require you to log in again
3. After logging in, close the browser and retry

### "Request timed out after N seconds"

**Full Error:**

```
Request timed out after 300 seconds
```

**Cause:** The request took longer than the configured timeout.

**Solution:**

1. Increase the timeout for complex queries:
   ```bash
   echo "..." | ah agent ask-expert --timeout 600
   ```
2. For deep research queries, use an even longer timeout:
   ```bash
   echo "..." | ah agent ask-expert --deep-research --timeout 900
   ```
3. Check if the service is experiencing slowdowns

### "Research brief cannot be empty"

**Full Error:**

```
Research brief cannot be empty
```

**Cause:** No input was provided to stdin.

**Solution:**
Ensure you are piping content to the command:

```bash
# Correct - pipe input
echo "Your question here" | ah agent ask-expert

# Also correct - heredoc
ah agent ask-expert <<EOF
Your multi-line
question here
EOF

# Wrong - no input piped
ah agent ask-expert  # This will fail
```

### "Invalid provider"

**Full Error:**

```
Invalid provider: xyz. Valid providers: chatgpt, claude, gemini, grok
```

**Cause:** An unsupported service was specified.

**Solution:**
Use one of the supported services:

```bash
echo "..." | ah agent ask-expert --service chatgpt
echo "..." | ah agent ask-expert --service claude
echo "..." | ah agent ask-expert --service gemini
echo "..." | ah agent ask-expert --service grok
```

## Browser Profile Issues

### Profile Structure

A valid browser profile has this structure:

```
<profile-name>/
  metadata.json        # Required - profile metadata
  browsers/            # Browser-specific data
    chromium/          # Chromium/Electron session data
      Default/         # Contains cookies, local storage, etc.
      ...
```

### Creating a New Profile

```bash
# Using the CLI
ah agent setup-browser-profile my-new-profile

# Or manually create the directory structure
mkdir -p ~/.local/share/agent-browser-profiles/my-new-profile/browsers/chromium
```

### Verifying Profile Metadata

Check that `metadata.json` contains valid content:

```json
{
  "schemaVersion": 1,
  "profileName": "default",
  "description": "My automation profile",
  "createdAt": "2025-01-01T12:00:00Z",
  "updatedAt": "2025-01-01T12:00:00Z",
  "createdBy": ["agent-harbor", "v1.0.0"],
  "loginExpectations": [
    {
      "origins": ["https://chatgpt.com", "https://chat.openai.com"],
      "username": "user@example.com"
    }
  ]
}
```

### Profile Location by Platform

| Platform | Default Location                                                                     |
| -------- | ------------------------------------------------------------------------------------ |
| macOS    | `~/Library/Application Support/agent-browser-profiles/`                              |
| Linux    | `~/.local/share/agent-browser-profiles/` or `$XDG_DATA_HOME/agent-browser-profiles/` |
| Windows  | `%APPDATA%\agent-browser-profiles\`                                                  |

### Environment Variable Overrides

```bash
# Override base directory
export AGENT_BROWSER_PROFILES_DIR=/custom/path/to/profiles

# Set default profile name
export AGENT_BROWSER_PROFILE=my-work-profile
```

## Authentication Problems

### Multi-Factor Authentication (MFA/2FA)

Some services require periodic MFA verification:

1. **First-time setup**: Always complete MFA during initial login
2. **Periodic re-verification**: Services may require MFA again after some time
3. **Session restoration**: If cookies are cleared, MFA is required again

**Solution:**
Open the profile browser and complete the MFA challenge:

```bash
npx tsx scripts/launch-profile-browser.ts --profile default https://claude.ai
```

### Cookie and Session Persistence

Sessions are stored in the browser profile's Chromium data directory. Issues can occur when:

1. **Cookies expire**: Most services have cookie expiration policies (days to weeks)
2. **Local storage cleared**: Some data may be stored in local storage instead of cookies
3. **Session invalidated server-side**: Services may invalidate sessions for security reasons

**Diagnosis:**

```bash
# Check if cookie database exists
ls -la ~/.local/share/agent-browser-profiles/default/browsers/chromium/Default/Cookies
```

### CAPTCHA Challenges

Services may present CAPTCHA challenges when detecting automation:

**Symptoms:**

- Login appears to work but requests fail
- Cloudflare "checking your browser" page
- reCAPTCHA or hCAPTCHA prompts

**Solutions:**

1. Open the profile browser in visible mode and solve the CAPTCHA:
   ```bash
   npx tsx scripts/launch-profile-browser.ts --profile default https://chatgpt.com
   ```
2. Wait and retry - some challenges are temporary
3. Use a different network if IP-based rate limiting is suspected

### Rate Limiting

Services may rate-limit requests:

**Symptoms:**

- HTTP 429 errors
- "Too many requests" messages
- Temporary blocks

**Solutions:**

1. Wait before retrying (typical: 1-60 minutes)
2. Reduce request frequency
3. Use different accounts for high-volume usage

## Session Management

### Refreshing Sessions

To refresh an expired session:

```bash
# 1. Open the profile browser
npx tsx scripts/launch-profile-browser.ts --profile default https://claude.ai

# 2. The browser will load with your saved profile
# 3. If logged out, log in again
# 4. Navigate around to ensure session is active
# 5. Close the browser - session is saved
```

### Using Multiple Profiles

For different accounts or purposes:

```bash
# Create work profile
ah agent setup-browser-profile work
npx tsx scripts/launch-profile-browser.ts --profile work https://chatgpt.com
# Log in with work account

# Create personal profile
ah agent setup-browser-profile personal
npx tsx scripts/launch-profile-browser.ts --profile personal https://chatgpt.com
# Log in with personal account

# Use specific profile
echo "..." | ah agent ask-expert --browser-profile work
echo "..." | ah agent ask-expert --browser-profile personal
```

### Clearing Profile Data

If you need to start fresh:

```bash
# Remove entire profile (CAUTION: deletes all saved sessions)
rm -rf ~/.local/share/agent-browser-profiles/default

# Create new profile
ah agent setup-browser-profile default
```

## Service-Specific Notes

### ChatGPT (chat.openai.com / chatgpt.com)

**Login URLs:**

- `https://chatgpt.com`
- `https://chat.openai.com`

**Common Issues:**

- Cloudflare verification on first visit
- Session cookies expire after ~2 weeks
- Plus/Pro account required for some models

**Authentication Indicators:**

- User avatar/menu in bottom-left corner
- Ability to see conversation history

### Claude (claude.ai)

**Login URL:** `https://claude.ai`

**Common Issues:**

- Anthropic may require phone verification
- Session management is strict
- Pro account required for extended thinking

**Authentication Indicators:**

- Account menu accessible
- Usage limits visible
- Model selector available

### Gemini (gemini.google.com)

**Login URL:** `https://gemini.google.com`

**Common Issues:**

- Requires Google account
- May redirect to Google sign-in
- Deep Research only available with Advanced subscription

**Authentication Indicators:**

- Google account avatar visible
- Gems/Extensions accessible
- Quality mode selector present

### Grok (x.com/i/grok)

**Login URL:** `https://x.com/i/grok` or `https://grok.com`

**Common Issues:**

- Requires X (Twitter) Premium subscription
- Session tied to X account
- May require Twitter-style verification

**Authentication Indicators:**

- X profile accessible
- Think Mode available
- DeepSearch option present

## Advanced Troubleshooting

### Using Alternative Browser Executable

The `--browser-executable` option allows you to use a standalone Chromium-based browser instead of the default Electron-based automation. This is useful for:

- Testing without the Agent Harbor desktop application installed
- CI/CD environments with headless browsers
- Debugging browser automation issues
- Using a specific browser version

#### Supported Browsers

The following Chromium-based browsers are supported:

| Browser            | Channels                  | Notes                                              |
| ------------------ | ------------------------- | -------------------------------------------------- |
| **Chromium**       | Stable                    | Open-source base of Chrome. Recommended for CI/CD. |
| **Google Chrome**  | stable, beta, dev, canary | Requires separate installation.                    |
| **Microsoft Edge** | stable, beta, dev, canary | Chromium-based Edge (not legacy Edge).             |

**Not supported:**

- Firefox (uses different engine)
- Safari/WebKit (uses different engine)
- Legacy Microsoft Edge (pre-Chromium)
- Other Chromium forks may work but are not tested

#### Version Requirements

The `--browser-executable` option uses Playwright 1.57.0 for browser automation. Playwright maintains compatibility with recent Chromium versions:

| Playwright Version | Chromium Version | Chrome/Edge Version    |
| ------------------ | ---------------- | ---------------------- |
| 1.57.0             | 136+             | Chrome 136+, Edge 136+ |

**Important notes:**

- Playwright works best with browser versions released within the past 6 months
- Very old browser versions may have protocol incompatibilities
- Canary/dev channels are supported but may be less stable
- Always use the latest stable release for production use

To check your browser version:

```bash
# Chromium
chromium --version

# Google Chrome
google-chrome --version

# Microsoft Edge
microsoft-edge --version
```

#### Finding Browser Executables

Common browser executable paths by platform:

**macOS:**

```bash
# Google Chrome
/Applications/Google\ Chrome.app/Contents/MacOS/Google\ Chrome

# Microsoft Edge
/Applications/Microsoft\ Edge.app/Contents/MacOS/Microsoft\ Edge

# Chromium (Homebrew)
/opt/homebrew/bin/chromium
# or
/usr/local/bin/chromium
```

**Linux:**

```bash
# Chromium
/usr/bin/chromium
/usr/bin/chromium-browser
/snap/bin/chromium

# Google Chrome
/usr/bin/google-chrome
/usr/bin/google-chrome-stable
/opt/google/chrome/chrome

# Microsoft Edge
/usr/bin/microsoft-edge
/usr/bin/microsoft-edge-stable
/opt/microsoft/msedge/msedge
```

**Windows:**

```batch
REM Google Chrome
"C:\Program Files\Google\Chrome\Application\chrome.exe"
"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"

REM Microsoft Edge
"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"

REM Chromium
"C:\Program Files\Chromium\Application\chrome.exe"
```

Use `which` or `where` to find the actual path:

```bash
# Linux/macOS
which chromium google-chrome microsoft-edge 2>/dev/null

# Windows
where chrome.exe msedge.exe
```

#### Usage Examples

```bash
# Basic usage with Chromium
echo "Research question..." | ah agent ask-expert \
  --browser-executable /usr/bin/chromium \
  --service claude

# Using Google Chrome on macOS
echo "..." | ah agent ask-expert \
  --browser-executable "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  --service chatgpt

# Using Edge on Linux
echo "..." | ah agent ask-expert \
  --browser-executable /usr/bin/microsoft-edge \
  --service gemini

# Set via environment variable for repeated use
export AGENT_RESEARCH_BROWSER_EXECUTABLE=/usr/bin/chromium
echo "..." | ah agent ask-expert --service claude
```

#### Profile Path Structure

When using `--browser-executable`, Playwright uses a persistent context with the following profile structure:

```
<profile-path>/browsers/chromium/
  Default/
    Cookies                 # Session cookies
    Local Storage/          # Web storage
    IndexedDB/              # Indexed database
    Cache/                  # Browser cache
    ...
```

**Profile compatibility notes:**

- Profiles are compatible between Chromium, Chrome, and Edge
- A profile authenticated in one browser can be used with another
- Profiles created by Electron can be used with standalone browsers
- However, some session data may not transfer between significantly different browser versions

#### Anti-Detection Configuration

When using `--browser-executable`, the following anti-detection flags are automatically applied:

```
--disable-blink-features=AutomationControlled
--disable-features=AutomationControlled
--no-first-run
--disable-infobars
```

Additionally, the `--enable-automation` flag is explicitly removed from Playwright's default arguments.

These flags help bypass common bot detection (e.g., Cloudflare) but are not guaranteed to work in all cases. For persistent detection issues:

1. Use the same browser for initial authentication (not headless)
2. Build up browsing history in the profile
3. Avoid rapid sequential requests
4. Consider using the Electron-based mode for better stealth

#### Troubleshooting Browser Executable Issues

**"Browser executable not found"**

- Verify the path exists: `ls -la /path/to/browser`
- Check the path is executable: `test -x /path/to/browser && echo OK`
- Use the full absolute path, not a symlink chain

**"Browser version too old"**

- Update your browser to the latest stable version
- Chromium 136+ is recommended for Playwright 1.57.0
- Use `--version` flag to check your browser version

**"Profile locked by another process"**

- Close any running browser instances using the same profile
- Check for zombie browser processes: `ps aux | grep chromium`
- Remove lock files: `rm <profile-path>/browsers/chromium/SingletonLock`

**"Page load timeout"**

- Increase timeout: `--timeout 600`
- Check network connectivity to the service
- Verify the browser can reach the service URL manually

### Debug Mode

Enable verbose logging:

```bash
# Set RUST_LOG for detailed output
RUST_LOG=debug echo "..." | ah agent ask-expert --service chatgpt --stream 2>&1
```

### Checking Browser Profile State

Inspect the profile's browser data:

```bash
# List profile contents
find ~/.local/share/agent-browser-profiles/default/browsers/chromium -type f | head -20

# Check cookie database exists
sqlite3 ~/.local/share/agent-browser-profiles/default/browsers/chromium/Default/Cookies \
  "SELECT host_key, name FROM cookies LIMIT 10;"
```

### Network Issues

If experiencing network problems:

```bash
# Test connectivity to services
curl -I https://chatgpt.com
curl -I https://claude.ai
curl -I https://gemini.google.com
curl -I https://grok.com

# Check for proxy issues
echo $HTTP_PROXY $HTTPS_PROXY
```

### Resetting Authentication State

If nothing else works:

1. **Remove profile cookies only:**

   ```bash
   rm ~/.local/share/agent-browser-profiles/default/browsers/chromium/Default/Cookies*
   ```

2. **Re-authenticate:**
   ```bash
   npx tsx scripts/launch-profile-browser.ts --profile default https://chatgpt.com
   # Log in fresh
   ```

### Common Anti-Detection Issues

The automation uses anti-detection flags, but services may still detect automation:

**Symptoms:**

- Frequent CAPTCHAs
- "Please verify you're human" prompts
- Requests failing after working initially

**Solutions:**

1. Use visible mode during setup (not headless)
2. Interact naturally during login (scroll, wait, click)
3. Avoid rapid consecutive requests
4. Use established profiles with browsing history

### Configuration Precedence Reference

When troubleshooting configuration issues, remember the precedence order:

1. **CLI arguments** (highest priority)
   - `--service`, `--browser-profile`, `--timeout`, `--stream`, `--browser-executable`, `--deep-research`

2. **Environment variables**
   - `AGENT_RESEARCH_SERVICE`
   - `AGENT_RESEARCH_PROFILE` (or `AGENT_BROWSER_PROFILE`)
   - `AGENT_RESEARCH_TIMEOUT`
   - `AGENT_RESEARCH_STREAM`
   - `AGENT_RESEARCH_BROWSER_EXECUTABLE`
   - `AGENT_RESEARCH_DEEP_RESEARCH`

3. **Configuration file** (`~/.config/agent-harbor/config.toml`)

   ```toml
   [research]
   service = "claude"
   browser-profile = "default"
   timeout = 600
   stream = true
   ```

4. **Built-in defaults** (lowest priority)
   - Service: chatgpt
   - Timeout: 300 seconds
   - Stream: false
   - Deep research: false

## Getting Help

If you continue to experience issues:

1. Check the [Ask-Expert Command documentation](./Ask-Expert-Command.md)
2. Review the [Browser Automation Development Guide](./Browser-Automation-Development-Guide.md)
3. Check service-specific status files in `electron-app/src/main/browser-automation/adapters/docs/`
4. File an issue with:
   - Error message (full output)
   - Service being used
   - Platform (macOS/Linux/Windows)
   - Steps to reproduce
