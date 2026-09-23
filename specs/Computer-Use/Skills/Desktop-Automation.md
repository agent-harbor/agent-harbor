---
name: desktop-automation
description: Control desktop applications through accessibility APIs. Use when the task involves native desktop apps, GUI testing, form filling, or any interaction with non-browser applications. Prefer accessibility tree (text) over screenshots.
---

## Desktop Automation — Usage Guidelines

When automating desktop applications, follow this priority order:

1. **Start with the accessibility tree.** Use `desktop_get_tree` or
   `desktop_find_elements` to understand the UI structure. Most
   interactions can be performed through `desktop_do_action` without
   coordinates — this is faster, more reliable, and uses fewer tokens
   than screenshot-based approaches.

2. **Use input simulation when accessibility actions aren't available.**
   Some applications don't expose all actions through accessibility APIs.
   In these cases, use `desktop_focus` to target the element, then
   `desktop_type` or `desktop_key` for keyboard input. Use coordinate-
   based `desktop_click` only as a last resort.

3. **Use screenshots for visual verification only.** Take screenshots
   to confirm visual outcomes (layout, colors, images) or when the
   accessibility tree doesn't provide enough information to proceed.
   Do not use screenshots as the primary method of understanding the UI.

4. **Use `desktop_run_script` for multi-step workflows.** When you need
   to perform a sequence of related actions, write a script rather than
   making many individual tool calls. This reduces round-trips and
   gives you transactional control.

## Available Tools

### Tier 1: Accessibility Tree (Preferred)

| Tool                    | Usage                                                    |
| ----------------------- | -------------------------------------------------------- |
| `desktop_get_tree`      | Get the UI structure — roles, names, states. Start here. |
| `desktop_find_elements` | Search by role, name, or state.                          |
| `desktop_get_element`   | Get details about a specific element by path.            |
| `desktop_do_action`     | Invoke an action: click, activate, set_value, expand.    |
| `desktop_get_text`      | Get text content of an element.                          |
| `desktop_focus`         | Set keyboard focus to an element.                        |

### Tier 2: Input Simulation

| Tool             | Usage                                        |
| ---------------- | -------------------------------------------- |
| `desktop_type`   | Type text at current focus.                  |
| `desktop_key`    | Press key combos: "ctrl+s", "Return", "Tab". |
| `desktop_click`  | Click at pixel coordinates (last resort).    |
| `desktop_scroll` | Scroll at a position.                        |
| `desktop_drag`   | Drag from one position to another.           |

### Tier 3: Visual (Verification Only)

| Tool                 | Usage                                          |
| -------------------- | ---------------------------------------------- |
| `desktop_screenshot` | Capture screen/region as image.                |
| `desktop_ocr`        | Extract text via OCR when accessibility fails. |

### Session Management

| Tool                 | Usage                                                        |
| -------------------- | ------------------------------------------------------------ |
| `desktop_launch`     | Start an app and wait for it in the tree.                    |
| `desktop_list_apps`  | List running apps with accessibility status.                 |
| `desktop_windows`    | List top-level windows and their workspace identity (macOS). |
| `desktop_wait`       | Wait for a UI condition to be met.                           |
| `desktop_run_script` | Execute a JS/TS automation script.                           |

## Workflow Example

```
1. desktop_get_tree → understand the UI
2. desktop_find_elements --role "text" --state "editable" → find form fields
3. desktop_focus <path> → focus the username field
4. desktop_type "admin" → type the username
5. desktop_key "Tab" → move to next field
6. desktop_type "password123" → type the password
7. desktop_find_elements --role "push button" --name "Login" → find submit
8. desktop_do_action <path> click → submit the form
9. desktop_get_text <status-path> → verify "Logged in" status
```
