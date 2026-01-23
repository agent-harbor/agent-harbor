# Browser Automation Development Guide

This guide documents the workflow and best practices for developing browser automation scripts for AI chat services using the Playwright MCP server with Claude Code.

## Development Workflow

The recommended workflow for developing browser automation is:

1. **Interactive Exploration** - Use Playwright MCP to explore the target UI interactively
2. **Document Selectors** - Record all discovered selectors and interaction patterns
3. **Create Automation Script** - Write a Playwright script based on discovered patterns
4. **Test and Iterate** - Run the script, fix issues, verify reproducibility

### Why This Workflow?

- **UI Discovery**: Modern web apps have complex, dynamic UIs. Interactive exploration reveals the actual DOM structure
- **Selector Stability**: The accessibility tree (used by Playwright MCP) provides stable selectors based on ARIA roles
- **Edge Cases**: Manual exploration uncovers edge cases like disabled buttons, loading states, and error handling

## Using Playwright MCP for Exploration

### Basic Navigation

```
Navigate to a URL:
  mcp__playwright__browser_navigate(url="https://chatgpt.com")

Take a snapshot of the accessibility tree:
  mcp__playwright__browser_snapshot()
```

### Understanding Snapshots

Playwright MCP returns accessibility tree snapshots in YAML format. Key elements have `ref` attributes for interaction:

```yaml
- button "Send prompt" [disabled] [ref=e122]:
    - img [ref=e123]
```

- `button "Send prompt"` - The element type and accessible name
- `[disabled]` - Element state
- `[ref=e122]` - Reference for clicking/typing
- `[cursor=pointer]` - Indicates element is clickable

### Typing Text

**Important**: Use `slowly: true` for proper JavaScript event triggering:

```
mcp__playwright__browser_type(
  element="Chat input",
  ref="e113",
  text="Your message here",
  slowly=true  # Triggers keydown/keyup events properly
)
```

Using `slowly: true` is critical because:

- Modern web apps listen for individual key events
- Fast filling bypasses JavaScript validation
- Submit buttons may not enable without proper events

### Clicking Elements

```
mcp__playwright__browser_click(
  element="Send prompt button",
  ref="e521"
)
```

## Common Issues and Solutions

### 1. Cloudflare CAPTCHA / Bot Detection

**Symptom**: Page shows "Verify you are human" Cloudflare challenge instead of the expected content

**Cause**: Headless browsers have different fingerprints that trigger bot detection

**Solutions**:

1. **Use visible mode**: Run with `--visible` flag instead of headless
2. **Use Playwright MCP**: The MCP may have better anti-detection measures
3. **Increase wait time**: Allow more time for page load before checking elements
4. **Check User-Agent**: Ensure browser UA matches a real browser

**Important**: Sites like ChatGPT, Claude, and other AI services have aggressive bot detection. For verification scripts:

- Interactive exploration with Playwright MCP usually works (visible browser)
- Headless verification may trigger CAPTCHA
- Consider using visible mode for critical operations

### 2. ERR_INSUFFICIENT_RESOURCES

**Symptom**: Console shows many `net::ERR_INSUFFICIENT_RESOURCES` errors, JavaScript doesn't function

**Cause**: System memory pressure or browser process has stale resource limits

**Solution**:

1. Check system memory: `free -h`
2. Close the browser completely: `mcp__playwright__browser_close()`
3. Verify process is gone: `pgrep -c chromium` should return 0
4. Reopen browser with fresh navigation

### 2. Submit Button Stays Disabled

**Symptom**: Text is entered but submit button remains disabled

**Cause**: JavaScript event handlers not triggered

**Solution**: Use `slowly: true` when typing

### 3. Profile Mismatch

**Symptom**: Browser uses wrong profile (not logged in, different user)

**Cause**: MCP configuration changed but Claude Code not restarted

**Solution**: Restart Claude Code to reload MCP configuration

**How to verify which profile is being used**:

```bash
# Check running Chromium process for --user-data-dir
pgrep -a chromium | grep user-data-dir

# Compare cookie file sizes between profiles
for p in default dev-all-services; do
  echo "$p: $(stat -c%s ~/.local/share/agent-browser-profiles/$p/browsers/chromium/Default/Cookies 2>/dev/null || echo 'N/A') bytes"
done
```

**Common pitfall**: Logins performed via MCP go to the profile specified in `~/.claude.json` at MCP startup time, not the current config. If you:

1. Start Claude Code with profile A
2. Change config to profile B
3. Perform logins via MCP

The logins will be in profile A, not B. Always restart after config changes.

### 4. Browser Process Accumulates Issues

**Symptom**: Behavior degrades over time

**Solution**: Periodically close and reopen the browser for a fresh session

## ChatGPT Selectors Reference

Based on exploration conducted 2026-01-23:

### Login State Detection

| Element        | Selector                           | Notes                    |
| -------------- | ---------------------------------- | ------------------------ |
| Profile menu   | `button "Open profile menu"`       | Contains user email/name |
| User email     | `generic` inside profile button    | Text content is email    |
| Plan indicator | `generic` with "Free"/"Plus"/"Pro" | Shows subscription tier  |

### Chat Input

| Element                  | Selector                          | Notes                         |
| ------------------------ | --------------------------------- | ----------------------------- |
| Input field              | `textbox "Ask anything"`          | Empty state                   |
| Input field (filled)     | `paragraph`                       | Changes type when has content |
| Submit button (disabled) | `button "Send prompt" [disabled]` | When input empty              |
| Submit button (enabled)  | `button "Send prompt"`            | Has `[cursor=pointer]`        |
| File upload              | `button "Add files and more"`     | Opens file picker             |
| Voice input              | `button "Dictate button"`         | Speech-to-text                |

### Message Structure

| Element               | Selector                                 | Notes                     |
| --------------------- | ---------------------------------------- | ------------------------- |
| User message          | `article` with `heading "You said:"`     | Contains user prompt      |
| AI response           | `article` with `heading "ChatGPT said:"` | Contains response         |
| Response text         | `paragraph` inside response article      | Main response content     |
| Response announcement | `generic` with "ChatGPT says: ..."       | Accessibility live region |

### Response Actions

| Element       | Selector                 | Notes                 |
| ------------- | ------------------------ | --------------------- |
| Copy          | `button "Copy"`          | Copies response       |
| Good response | `button "Good response"` | Thumbs up             |
| Bad response  | `button "Bad response"`  | Thumbs down           |
| Share         | `button "Share"`         | Share dialog          |
| Switch model  | `button "Switch model"`  | Change model mid-chat |
| More actions  | `button "More actions"`  | Additional options    |

### Chat Navigation

| Element   | Selector                                   | Notes                    |
| --------- | ------------------------------------------ | ------------------------ |
| New chat  | `link "New chat Control Shift O"`          | Creates new conversation |
| Search    | `generic "Search chats"`                   | Search dialog            |
| Chat list | `generic` under "Your chats"               | Contains chat links      |
| Chat item | `link "<title> Open conversation options"` | URL pattern: `/c/<id>`   |

### Model Selection

| Element        | Selector                                        | Notes                   |
| -------------- | ----------------------------------------------- | ----------------------- |
| Model button   | `button "Model selector, current model is X.X"` | Opens dropdown          |
| Model menu     | `menu "Model selector..."`                      | Dropdown container      |
| Model option   | `menuitem`                                      | Individual model choice |
| Selected model | `menuitem` with checkmark `img`                 | Currently active        |

### Sidebar Sections

| Element          | Selector                         | Notes           |
| ---------------- | -------------------------------- | --------------- |
| GPTs section     | `button "GPTs" [expanded]`       | Custom GPT list |
| Projects section | `button "Projects" [expanded]`   | Project list    |
| Chats section    | `button "Your chats" [expanded]` | Chat history    |

## Streaming Detection

To detect when a response is complete:

1. **Response article appears**: `article` with `heading "ChatGPT said:"`
2. **Content updates**: `paragraph` inside article changes
3. **Actions appear**: Copy/Good/Bad response buttons become visible
4. **Stop button disappears**: `button "Stop generating"` is no longer present

For streaming observation, poll the page state and watch for:

- Text content length increasing in the response paragraph
- Presence of action buttons indicating completion

## Sample Automation Flow

```typescript
// 1. Navigate to ChatGPT
await page.goto('https://chatgpt.com');

// 2. Verify logged in (look for email in profile)
const profileButton = page.getByRole('button', { name: /Open profile menu/ });
await expect(profileButton).toContainText(/@/); // Contains email

// 3. Type prompt slowly to trigger events
await page.getByPlaceholder('Ask anything').pressSequentially('Your prompt here');

// 4. Wait for submit button to be enabled
const submitButton = page.getByTestId('send-button');
await expect(submitButton).toBeEnabled();

// 5. Click submit
await submitButton.click();

// 6. Wait for response to complete
await page.waitForSelector('button:has-text("Good response")');

// 7. Extract response
const response = await page.locator('article:has-text("ChatGPT said:") paragraph').textContent();
```

## Profile Management

Browser profiles store authentication state. Key paths:

```
~/.local/share/agent-browser-profiles/
├── dev-all-services/           # Consolidated dev profile
│   ├── browsers/
│   │   └── chromium/          # Chromium user data directory
│   └── metadata.json          # Profile metadata
```

The MCP configuration in `~/.claude.json` specifies which profile to use:

```json
{
  "mcpServers": {
    "playwright": {
      "args": ["--user-data-dir", "/path/to/profile/browsers/chromium"]
    }
  }
}
```

## Best Practices

1. **Always close browser when done** - Frees resources, ensures clean state
2. **Use slowly: true for all typing** - Ensures JavaScript handlers fire
3. **Check system resources before automation** - Memory pressure causes failures
4. **Restart Claude Code after config changes** - MCP reads config at startup
5. **Document selectors immediately** - UI may change between sessions
6. **Use accessibility selectors** - More stable than CSS selectors
7. **Handle loading states** - Wait for elements to be enabled/visible
8. **Verify login state first** - Check for user email/name in UI
