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
  - [Managed Login Acquisition](#managed-login-acquisition)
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
   ah browser-profiles create default && ah browser-profiles login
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

1. Rerun the request once so Agent Harbor can try the managed recovery flow:
   ```bash
   echo "..." | ah agent ask-expert --service claude
   ```
2. On Linux M4, if recovery still needs user action, open the login flow directly:
   ```bash
   ah desktop login-session --profile default --service claude
   ```
3. On macOS M8, recovery now includes browser survey plus best-effort session import, but not the interactive `ah desktop login-session` surface yet. If recovery still fails, refresh the managed profile manually with:
   ```bash
   ah browser-profiles login --profile default
   ```
4. Complete the login flow in the surfaced or manual browser window.
5. Retry the request after authentication is detected.

### "Session expired"

**Full Error:**

```
Session expired for chatgpt
```

**Cause:** Your authentication session with the service has expired.

**Solution:**

1. First rerun the request once so Agent Harbor can try managed recovery automatically:
   ```bash
   echo "..." | ah agent ask-expert --service chatgpt
   ```
2. On Linux M4, if recovery still needs user action, re-authenticate with the managed login flow:
   ```bash
   ah desktop login-session --profile default --service chatgpt
   ```
3. On macOS M8, the automatic recovery path is limited to status check, browser survey, and best-effort import. If that fails, use:
   ```bash
   ah browser-profiles login --profile default
   ```
4. The service may require you to log in again.
5. After authentication is detected, rerun the request.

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
ah browser-profiles create my-new-profile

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
# Create work profile and log in
ah browser-profiles create work
ah browser-profiles login --profile work --services chatgpt
# Log in with work account

# Create personal profile and log in
ah browser-profiles create personal
ah browser-profiles login --profile personal --services chatgpt
# Log in with personal account

# Use specific profile
echo "..." | ah agent ask-expert --browser-profile work
echo "..." | ah agent ask-expert --browser-profile personal
```

### Clearing Profile Data

If you need to start fresh:

```bash
# Remove entire profile (CAUTION: deletes all saved sessions)
ah browser-profiles delete default --force

# Create new profile
ah browser-profiles create default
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

### Managed Login Acquisition

Browser-backed requests can recover from missing or expired authentication by
running Agent Harbor's managed login-acquisition workflow instead of relying
only on ad hoc manual profile launches.

- `ah desktop login-session` is the direct entrypoint for this flow.
- `ah ask --allow-login` may reach the same flow when provider selection needs
  an unauthenticated browser-backed service.
- `ah agent ask-expert` may also reach the flow automatically after an
  authentication failure while retrying the request.
- The workflow order is: verify current status, survey installed browsers,
  attempt best-effort session import into the managed profile, verify again,
  then fall back to interactive login where the platform supports it.
- Linux M4 implements the full flow, including interactive login surfacing.
- macOS M8 implements status check, browser survey, and best-effort import.
  Interactive `ah desktop login-session` surfacing is still pending until M9.
- Local desktop surfacing only happens when the CLI is running locally with an
  interactive TTY and an available display; REST-backed or otherwise
  non-interactive invocations stay on the WebUI `/remote-view` path even if a
  display exists.
- `gemini` uses a real Chromium-family browser with `--password-store=basic`
  because Google-backed OAuth rejects embedded Electron login.
- `chatgpt`, `claude`, and `grok` continue to surface login in the Electron
  automation host in the current Linux M4 implementation.
- Browser-session import is active on Linux now, but it is still best-effort.
  The runtime can migrate valid unexpired sessions from surveyed
  Chromium-family or Firefox profiles into the managed profile. On macOS M8 it
  can also detect Safari and fail closed when Safari's cookie store is blocked
  by Full Disk Access. If the source store is unreadable, permission-gated, or
  missing the required provider cookies, AH fails closed and falls through to
  interactive login on Linux or to manual reauthentication on macOS until M9.

### Safari Full Disk Access on macOS

Safari import on macOS M8 is intentionally fail-closed. If Agent Harbor cannot
read Safari's cookie store at
`~/Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies`,
it reports Safari as blocked rather than trying a partial import.

Recovery options:

1. Grant Full Disk Access to the terminal or app invoking Agent Harbor, then rerun the request.
2. Let Agent Harbor import from a surveyed Chromium-family or Firefox profile instead, if one already has a valid session.
3. Reauthenticate the managed profile manually with `ah browser-profiles login --profile <name>` until macOS interactive login lands in M9.

If you have an older setup using `--browser-executable` or
`AH_AGENT_BROWSER_EXECUTABLE`, treat those overrides as deprecated. Current
browser automation uses the Electron app browser, and the deprecated override is
ignored.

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
   - `--service`, `--browser-profile`, `--timeout`, `--stream`, `--deep-research`

2. **Environment variables**
   - `AGENT_RESEARCH_SERVICE`
   - `AGENT_RESEARCH_PROFILE` (or `AGENT_BROWSER_PROFILE`)
   - `AGENT_RESEARCH_TIMEOUT`
   - `AGENT_RESEARCH_STREAM`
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
   - Browser runtime: Electron automation browser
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
