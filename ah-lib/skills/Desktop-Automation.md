---
name: desktop-automation
description: Control desktop applications through accessibility APIs, and capture an existing application's screens as visual source material. Use when the task involves native desktop apps, GUI testing, form filling, any interaction with non-browser applications, or mockups of an existing product. To understand a UI, prefer the accessibility tree (text) over screenshots; to gather visual source material, run a capture pass.
---

## Desktop Automation — Usage Guidelines

A screenshot can serve two different purposes, and the guidance for them is
opposite:

- **Understanding a UI** — finding elements, deciding what to act on, checking
  that an action worked. The accessibility tree answers these questions; a
  screenshot is only for _visual verification_ of what the tree cannot tell
  you. Follow [Understanding and operating a UI](#understanding-and-operating-a-ui).
- **Gathering visual source material** — capturing what an existing product
  looks like, so you can build mockups from it, show a user their own screen,
  or let them mark it up. Here the image _is_ the deliverable, and the
  accessibility tree cannot stand in for it. Follow
  [Gathering visual source material](#gathering-visual-source-material).

Both uses are legitimate. Decide which one you are doing before you take a
screenshot.

## Understanding and operating a UI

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

3. **While understanding a UI, use screenshots for visual verification
   only.** Take screenshots to confirm visual outcomes (layout, colors,
   images) or when the accessibility tree doesn't provide enough
   information to proceed. Do not use screenshots as the primary method of
   understanding the UI. (This rule is about understanding; it does not
   apply to gathering source material.)

4. **Use `desktop_run_script` for multi-step workflows.** When you need
   to perform a sequence of related actions, write a script rather than
   making many individual tool calls. This reduces round-trips and
   gives you transactional control.

## Gathering visual source material

When the task is to change an existing product, capture its screens first and
build mockups from them, rather than from a guess about what the product looks
like. Do it with a **capture pass**, not with ad-hoc screenshots: a capture
pass records how each screen was reached, writes the captures where a feedback
request can attach them, and refuses blank frames. A loose `desktop_screenshot`
does none of those things.

1. **Write a capture plan** (JSON): `reset` steps that return the application
   to its start screen, and one `route` per screen worth capturing — the steps
   that reach it from the start screen. Steps are `{"key": "ctrl+p"}`,
   `{"type": "text"}`, `{"click": {"x": 10, "y": 20}}`,
   `{"action": {"path": "...", "action": "click"}}` and `{"wait": 250}`. Use
   the accessibility tree to _find_ the routes; the capture pass then records
   them.

   ```json
   {
     "reset": [{ "key": "Escape" }],
     "routes": [
       { "name": "home" },
       { "name": "settings-by-shortcut", "steps": [{ "key": "ctrl+p" }] },
       { "name": "settings-via-about", "steps": [{ "key": "ctrl+i" }, { "key": "Return" }] }
     ]
   }
   ```

2. **Run it into the feedback content directory** of the request you will ask
   with (or a directory you will upload as one):

   ```
   ah desktop capture-pass --plan plan.json --content-dir .ah/feedback/<task>/<feedback> --json
   ```

   Each distinct screen lands at `assets/captures/<screen>.png`, captured as
   its own window (`--full-screen` captures the whole display). Screens are
   identified by the window the platform reports as focused, so a screen
   reached two ways is one screen with both routes recorded. Where the window
   title does not change between screens, declare `"screen": "<name>"` on the
   routes.

3. **Read `data/captures.json`.** For every screen it lists the routes that
   reached it, a ready-made `attachment` to put on a feedback request as it
   stands, and a `sourceCapture` value.

4. **Tie every mockup to its screen.** On each mockup attachment, set
   `sourceCapture` to the value the manifest gives for the screen it was built
   from. The user's marks on the mockup then come back carrying that same
   `sourceCapture`, so you can relate every annotation to the real screen and
   the route that reaches it. Naming the capture also marks the mockup as
   derived from the user's product, so every surface shows it with the
   mockup disclaimer (the Design-First skill, "Always mark a derived
   mockup").

**When capture fails, the pass says why — fix the cause.** It refuses a
display it cannot capture (no display, a compositor that is gone, on macOS no
logged-in GUI session or no Screen Recording permission) before taking a
step, and rejects a frame that decodes to a single color or is fully
transparent rather than storing it. Never substitute a blank image, or a
screenshot of something else, for a capture that failed: a black rectangle
reads as a sparse UI. Capture works headless on Linux, in the session
`ah desktop session new` starts; macOS has no headless capture.

## Available Tools

### Tier 1: Accessibility Tree (Preferred for understanding a UI)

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

### Tier 3: Visual Verification (while understanding a UI)

| Tool                 | Usage                                          |
| -------------------- | ---------------------------------------------- |
| `desktop_screenshot` | Capture screen/region as image.                |
| `desktop_ocr`        | Extract text via OCR when accessibility fails. |

### Visual Source Material (for mockups of an existing product)

| Command                   | Usage                                                                                    |
| ------------------------- | ---------------------------------------------------------------------------------------- |
| `ah desktop capture-pass` | Capture every screen a plan reaches, with its routes, into a feedback content directory. |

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
