<!-- cspell:words Appium XCUI toolkits libei atspi MSAA -->

## Computer Use — Agent Cookbook

This document describes how an AI agent should approach common desktop automation tasks using Agent Harbor's computer use MCP tools. It covers both the **accessibility-first ("blind user") approach** and the **visual fallback**, showing the expected tool sequences for each scenario.

The cookbook serves as the basis for the agent skill file shipped with the MCP server — agents are instructed to follow these patterns.

### General Principles

1. **Start blind, add sight when needed.** The accessibility tree gives you structured, token-efficient, deterministic information. Screenshots are expensive (tokens), slow (round-trips), and lossy (coordinates drift between runs). Use screenshots only for visual verification or when the accessibility tree is empty.

2. **Name elements, don't coordinate them.** When interacting via the accessibility tree, reference elements by role and name (e.g., "the button named Save"). When the visual fallback is needed, reference by coordinates — but prefer accessibility actions first.

3. **Wait for state changes, don't sleep.** After performing an action, use `desktop_wait` with a condition rather than a fixed delay. The accessibility tree reflects state changes immediately (a dialog appearing, a button becoming enabled, text content changing).

4. **Script multi-step flows.** When a task involves more than 2–3 sequential actions, use `desktop_run_script` to batch them. This reduces round-trips and lets you handle intermediate failures within the script.

---

### Getting the Current Contents of the Screen

#### Accessibility-first approach (preferred)

```
Tool: desktop_get_tree
Parameters: { max_depth: 3 }
```

Returns a structured representation like:

```
[application] Firefox
  [frame] "My Page - Mozilla Firefox"
    [menu_bar] ""
      [menu] "File"
      [menu] "Edit"
      [menu] "View"
    [toolbar] "Navigation"
      [entry] "URL Bar" value="https://example.com" focused=true
      [button] "Reload"
    [document] "My Page"
      [heading] "Welcome" level=1
      [paragraph] "Hello, world."
      [button] "Sign In" enabled=true
      [button] "Cancel" enabled=true
```

This tells the agent everything a screen reader would announce: which application is active, what elements exist, their roles, names, states, and available actions. No pixels, no vision model, no OCR.

For a specific application:

```
Tool: desktop_get_tree
Parameters: { app: "Firefox", max_depth: 5 }
```

#### Visual fallback

When the accessibility tree is empty or insufficient (e.g., a game, a custom-rendered canvas, a legacy app without accessibility support):

```
Tool: desktop_screenshot
Parameters: {}
```

Returns a base64-encoded image. The agent analyzes the image visually. If text extraction is needed from the screenshot:

```
Tool: desktop_ocr
Parameters: {}
```

Returns recognized text with bounding boxes, which can then be used for coordinate-based clicking.

---

### Launching an Application

```
Tool: desktop_launch
Parameters: { command: "firefox", args: ["--new-window", "https://example.com"] }
```

This launches the application and **waits for it to appear in the accessibility tree** before returning. The return value includes the application's accessibility tree entry, confirming it's ready for interaction.

If the application takes time to load its UI (e.g., an IDE loading a project), follow up with a wait:

```
Tool: desktop_wait
Parameters: { condition: "element_exists(app='Code', role='tree', name='Explorer')", timeout: 30 }
```

---

### Finding UI Elements

#### By role and name

```
Tool: desktop_find_elements
Parameters: { role: "button", name: "Save" }
```

Returns all matching elements with their tree paths:

```json
[
  {
    "path": "/Firefox/frame[0]/toolbar[1]/button[3]",
    "name": "Save",
    "role": "button",
    "enabled": true,
    "actions": ["click", "press"]
  },
  {
    "path": "/Firefox/frame[0]/dialog[0]/button[1]",
    "name": "Save",
    "role": "button",
    "enabled": true,
    "actions": ["click", "press"]
  }
]
```

#### By partial name match

```
Tool: desktop_find_elements
Parameters: { name: "Save*", app: "LibreOffice" }
```

Matches "Save", "Save As...", "Save All", etc.

#### By state

```
Tool: desktop_find_elements
Parameters: { role: "button", state: "focused" }
```

Finds the currently focused button.

---

### Clicking a Named Button

#### Accessibility-first (preferred)

The agent finds the element and invokes its action directly — no coordinates needed:

```
Tool: desktop_find_elements
Parameters: { role: "button", name: "Save" }
→ Returns path: "/LibreOffice/frame[0]/toolbar[0]/button[5]"

Tool: desktop_do_action
Parameters: { path: "/LibreOffice/frame[0]/toolbar[0]/button[5]", action: "click" }
```

This uses the application's own click handler via the accessibility API — the same mechanism a screen reader's "activate" command uses. It works regardless of the button's position on screen, whether it's partially obscured, or how the window is sized.

#### Visual fallback

When the accessibility tree doesn't expose the button (rare, but possible with custom widgets):

```
Tool: desktop_screenshot
Parameters: { app: "CustomApp" }
→ Agent identifies button position visually at approximately (450, 320)

Tool: desktop_click
Parameters: { coordinate: [450, 320] }
```

---

### Typing Text into a Field

#### Accessibility-first

Focus the element via the accessibility tree, then type:

```
Tool: desktop_find_elements
Parameters: { role: "entry", name: "Search" }
→ Returns path: "/Firefox/frame[0]/toolbar[0]/entry[0]"

Tool: desktop_focus
Parameters: { path: "/Firefox/frame[0]/toolbar[0]/entry[0]" }

Tool: desktop_type
Parameters: { text: "search query" }
```

Or set the value directly if the element supports it:

```
Tool: desktop_do_action
Parameters: { path: "/Firefox/frame[0]/toolbar[0]/entry[0]", action: "set_value", value: "search query" }
```

#### For complex input (keyboard shortcuts)

```
Tool: desktop_key
Parameters: { key: "ctrl+a" }  # Select all

Tool: desktop_type
Parameters: { text: "replacement text" }
```

---

### Reading Text Content

#### From a specific element

```
Tool: desktop_get_text
Parameters: { path: "/TextEditor/frame[0]/document[0]" }
```

Returns the full text content of the element — useful for reading document content, log output, terminal text, etc.

#### From the focused element

```
Tool: desktop_find_elements
Parameters: { state: "focused" }
→ Returns the focused element path

Tool: desktop_get_text
Parameters: { path: "<focused element path>" }
```

---

### Waiting for Screen Reader Output / State Changes

Unlike screenshot-based approaches where the agent must poll by taking repeated screenshots, the accessibility tree reflects state changes immediately. Use `desktop_wait` to block until a condition is met:

#### Wait for an element to appear

```
Tool: desktop_wait
Parameters: { condition: "element_exists(role='dialog', name='Save As')", timeout: 10 }
```

#### Wait for text content to change

```
Tool: desktop_wait
Parameters: { condition: "text_contains(path='/Terminal/document[0]', text='Build succeeded')", timeout: 60 }
```

#### Wait for a state change

```
Tool: desktop_wait
Parameters: { condition: "state_equals(path='/App/button[0]', state='enabled')", timeout: 5 }
```

#### Wait for an element to disappear (e.g., a loading spinner)

```
Tool: desktop_wait
Parameters: { condition: "not(element_exists(role='progress_bar', app='IDE'))", timeout: 30 }
```

This is analogous to a blind user waiting for their screen reader to announce a change — the system notifies the agent when the accessibility tree updates, rather than requiring the agent to continuously take screenshots and re-analyze them.

---

### Taking Screenshots

#### Full screen

```
Tool: desktop_screenshot
Parameters: {}
```

#### Specific application window

```
Tool: desktop_screenshot
Parameters: { app: "Firefox" }
```

Captures only the application's window, not the full desktop. Useful for focused visual verification.

#### Specific region

```
Tool: desktop_screenshot
Parameters: { region: [100, 200, 500, 400] }
```

Captures the rectangle from (100, 200) to (500, 400). Useful when you know approximately where the visual information is (e.g., a chart area, an image preview).

#### Combining accessibility + screenshot for verification

A common pattern: use the accessibility tree to perform actions, then take a screenshot to verify the visual result.

```
# 1. Find and click the "Apply Theme" button via accessibility
Tool: desktop_find_elements → get path
Tool: desktop_do_action → click

# 2. Wait for the theme to apply
Tool: desktop_wait
Parameters: { condition: "not(element_exists(role='progress_bar'))", timeout: 5 }

# 3. Screenshot to verify the visual result
Tool: desktop_screenshot
Parameters: { app: "Settings" }
```

---

### Scrolling

#### Accessibility-first

Find a scrollable container and scroll it:

```
Tool: desktop_find_elements
Parameters: { role: "scroll_pane", app: "FileManager" }
→ Returns path

Tool: desktop_do_action
Parameters: { path: "<scroll pane path>", action: "scroll", value: "down" }
```

#### Input simulation fallback

When the element doesn't support scroll actions:

```
Tool: desktop_scroll
Parameters: { coordinate: [400, 300], direction: "down", amount: 3 }
```

---

### Navigating Menus

Menus are well-represented in accessibility trees. The agent can navigate them structurally:

```
# Open the File menu
Tool: desktop_find_elements
Parameters: { role: "menu", name: "File" }
→ path: "/App/frame[0]/menu_bar[0]/menu[0]"

Tool: desktop_do_action
Parameters: { path: "/App/frame[0]/menu_bar[0]/menu[0]", action: "click" }

# Wait for submenu to appear
Tool: desktop_wait
Parameters: { condition: "element_exists(role='menu_item', name='Export As...')", timeout: 3 }

# Click the menu item
Tool: desktop_find_elements
Parameters: { role: "menu_item", name: "Export As..." }
Tool: desktop_do_action
Parameters: { path: "<menu item path>", action: "click" }
```

Alternatively, use keyboard shortcuts when available:

```
Tool: desktop_key
Parameters: { key: "alt+f" }  # Open File menu

Tool: desktop_wait
Parameters: { condition: "element_exists(role='menu_item', name='Export As...')", timeout: 3 }

Tool: desktop_key
Parameters: { key: "e" }  # Accelerator key for Export
```

---

### Handling Dialogs

Dialogs appear as distinct elements in the accessibility tree. The agent detects them via waits:

```
# After triggering a "Save As" action, wait for the dialog
Tool: desktop_wait
Parameters: { condition: "element_exists(role='dialog', name='Save As')", timeout: 5 }

# Get the dialog's tree to understand its structure
Tool: desktop_get_tree
Parameters: { app: "LibreOffice" }
→ The dialog appears as a child of the application with its own fields, buttons, etc.

# Fill in the filename
Tool: desktop_find_elements
Parameters: { role: "entry", name: "File name" }
Tool: desktop_do_action
Parameters: { path: "<entry path>", action: "set_value", value: "report.pdf" }

# Click Save
Tool: desktop_find_elements
Parameters: { role: "button", name: "Save" }
Tool: desktop_do_action
Parameters: { path: "<button path>", action: "click" }

# Wait for dialog to close
Tool: desktop_wait
Parameters: { condition: "not(element_exists(role='dialog', name='Save As'))", timeout: 5 }
```

---

### Drag and Drop

Drag and drop is not well-supported by accessibility APIs — it's inherently a visual/spatial operation. Use input simulation:

```
Tool: desktop_drag
Parameters: { from: [100, 200], to: [400, 200] }
```

To get the coordinates, either:

- Read element bounds from the accessibility tree (elements include bounding rectangles)
- Take a screenshot and identify positions visually

---

### Multi-Step Workflow with Script

For complex workflows, use `desktop_run_script` to batch operations:

```
Tool: desktop_run_script
Parameters: {
  script: "
    // Launch the app and wait for it
    await desktop.launch('gimp');
    await desktop.wait('element_exists(app=\"GIMP\", role=\"frame\")');

    // Open a file via menu
    const fileMenu = await desktop.findElements({ role: 'menu', name: 'File' });
    await desktop.doAction(fileMenu[0].path, 'click');
    await desktop.wait('element_exists(role=\"menu_item\", name=\"Open...\")');

    const openItem = await desktop.findElements({ role: 'menu_item', name: 'Open...' });
    await desktop.doAction(openItem[0].path, 'click');

    // Handle the file dialog
    await desktop.wait('element_exists(role=\"dialog\", name=\"Open Image\")');
    const filenameEntry = await desktop.findElements({ role: 'entry', name: 'Name' });
    await desktop.doAction(filenameEntry[0].path, 'set_value', '/tmp/photo.jpg');

    const openButton = await desktop.findElements({ role: 'button', name: 'Open' });
    await desktop.doAction(openButton[0].path, 'click');

    // Wait for image to load and take a screenshot
    await desktop.wait('element_exists(role=\"canvas\")', 15);
    const screenshot = await desktop.screenshot({ app: 'GIMP' });

    return { text: 'Image opened successfully', screenshots: [screenshot] };
  "
}
```

This executes as a single tool call, avoiding multiple round-trips.

---

### Screen Reader Mode — Experiencing Apps as a Blind User

The tools above query the accessibility tree _structurally_ — like an API. Screen reader mode simulates the actual _experience_ of a blind user: what gets announced, in what order, with what context. See [Accessibility-Testing](Accessibility-Testing.md) for full details on how speech capture works.

#### Starting a screen reader session

```
Tool: desktop_sr_start
Parameters: {}
→ Starts Orca (Linux), NVDA (Windows), or VoiceOver (macOS)
   with text capture — no audio is produced.
```

#### Navigating like a blind user

Instead of finding elements by name and clicking them, navigate sequentially:

```
# Tab through interactive elements
Tool: desktop_sr_navigate
Parameters: { command: "next" }
→ Returns: "Email address, edit, required"

Tool: desktop_sr_navigate
Parameters: { command: "next" }
→ Returns: "Password, edit, required, protected"

Tool: desktop_sr_navigate
Parameters: { command: "next" }
→ Returns: "Remember me, check box, not checked"

Tool: desktop_sr_navigate
Parameters: { command: "next_button" }
→ Returns: "Sign In, button"
```

This reveals the _experience_: Are fields labeled? Is the tab order logical? Are required states announced?

#### Checking what was announced after an action

```
# Click a button via accessibility
Tool: desktop_do_action
Parameters: { path: "/App/dialog[0]/button[1]", action: "click" }

# Check what the screen reader announced in response
Tool: desktop_sr_get_speech
Parameters: { clear: true }
→ Returns: "Processing, please wait..., status\nDone. 3 items saved., alert"
```

This captures live region updates, status messages, and error announcements — things invisible in the accessibility tree snapshot.

#### Asserting specific announcements (for CI/testing)

```
Tool: desktop_sr_navigate
Parameters: { command: "next_heading" }

Tool: desktop_sr_assert_speech
Parameters: { expected: "Results, heading level 2", timeout: 5 }
→ Passes or fails with expected vs. actual text
```

#### Reading order verification

```
Tool: desktop_sr_navigate
Parameters: { command: "read_all" }
→ Returns the complete reading order — every element
   in the order a blind user would encounter them.
   This catches problems like:
   - Visually-hidden skip links missing from the reading order
   - Footer content read before main content
   - Decorative images announced unnecessarily
```

#### Combining structural and experiential approaches

The most effective pattern uses _both_:

1. **Structural queries** (Tier 1 tools) for reliable automation — finding elements, clicking buttons, filling forms.
2. **Screen reader capture** for verification — confirming what a blind user would hear after each action.

```
# Structural: fill a form reliably
Tool: desktop_find_elements → get email field path
Tool: desktop_do_action → set_value "user@example.com"
Tool: desktop_find_elements → get submit button path
Tool: desktop_do_action → click

# Experiential: verify the result is announced accessibly
Tool: desktop_sr_get_speech
Parameters: { clear: true }
→ Should include an announcement like "Form submitted, alert"
   If nothing is announced, the success message isn't accessible.
```

---

### Cross-Platform Considerations

#### Applications with poor accessibility support

Some applications (especially games, custom-rendered UIs, Electron apps with poor ARIA) may have sparse or empty accessibility trees. The agent should detect this and escalate:

```
Tool: desktop_get_tree
Parameters: { app: "CustomApp" }
→ Returns nearly empty tree: [application] CustomApp / [frame] "CustomApp"

# Accessibility tree is insufficient — fall back to visual
Tool: desktop_screenshot
Parameters: { app: "CustomApp" }
→ Agent analyzes screenshot visually

Tool: desktop_ocr
Parameters: { app: "CustomApp" }
→ Returns text with bounding boxes for coordinate-based interaction
```

#### Platform-specific accessibility quirks

- **GTK apps** (GNOME): Excellent AT-SPI support. Most elements expose rich roles, names, and actions.
- **Qt apps** (KDE): Good support via QAccessible → AT-SPI bridge. Some custom widgets may have gaps.
- **Electron apps**: Accessibility varies by application. Chromium's accessibility is generally good but must be enabled (`--force-renderer-accessibility`).
- **Java Swing**: Good AT-SPI support via Java Access Bridge.
- **macOS native apps** (AppKit/SwiftUI): Excellent NSAccessibility support.
- **Windows native apps** (WPF/WinForms): Excellent UI Automation support.
- **Windows legacy apps** (Win32): Variable — depends on whether the app implements MSAA/UIA patterns.

---

### Comparison: Accessibility-First vs. Claude's Built-in Computer Use

| Aspect                         | Claude Computer Use                             | Agent Harbor (Accessibility-First)                 |
| ------------------------------ | ----------------------------------------------- | -------------------------------------------------- |
| **Primary perception**         | Screenshot (vision model)                       | Accessibility tree (structured text)               |
| **Element identification**     | Pixel coordinates from screenshot analysis      | Role + name from accessibility tree                |
| **Actions**                    | Mouse/keyboard simulation at coordinates        | Accessibility actions (click, activate, set_value) |
| **Waiting**                    | Take screenshot, analyze, retry                 | `desktop_wait` with accessibility tree conditions  |
| **Token cost per observation** | ~1000+ tokens (image)                           | ~50–200 tokens (structured text)                   |
| **Reliability**                | Sensitive to resolution, theme, font changes    | Robust — structural, not visual                    |
| **Speed**                      | ~2–5s per action (screenshot + vision analysis) | ~100–500ms per action (tree query + action)        |
| **Multi-step**                 | One action per round-trip                       | Scripts batch many actions                         |
| **Fallback**                   | N/A (screenshots only)                          | Screenshots + OCR when accessibility insufficient  |

The accessibility-first approach is faster, cheaper, more reliable, and uses fewer tokens — at the cost of not working for applications without accessibility support, where the visual fallback is needed.

Agent Harbor uniquely adds a third mode — **screen reader simulation** — that neither Claude's computer use nor raw accessibility tree inspection provides: capturing what a blind user would actually hear, enabling genuine accessibility testing alongside automation.
