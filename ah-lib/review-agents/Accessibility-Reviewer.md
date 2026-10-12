---
title: Accessibility Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Accessibility Reviewer

Reviews UI and TUI code for accessibility issues including keyboard navigation, screen reader support, and visual accessibility. This reviewer can operate in diff-only mode or with runtime validation.

## Rationale

Accessible software benefits everyone and is often legally required. AI-generated UI code frequently lacks proper accessibility attributes. This reviewer catches missing labels, broken navigation, and contrast issues.

## Prompt

````
TOPIC: ACCESSIBILITY (UI/TUI)

CONTEXT:
- Target WCAG Level: ${wcag_level}

Review mode depends on context:
- DIFF ONLY: Review the diff for accessibility patterns and antipatterns
- RUNTIME: If you can run the app, validate keyboard nav, focus, and screen reader

DIFF-ONLY CHECKLIST:

1. SEMANTIC STRUCTURE
   - Missing or inappropriate ARIA roles
   - Non-semantic elements used for interactive content (<div onclick>)
   - Missing form labels (label/for or aria-label)
   - Images without alt text
   - Tables without headers

2. KEYBOARD ACCESSIBILITY
   - Interactive elements not focusable (missing tabindex)
   - Focus traps (can enter but not exit with keyboard)
   - No visible focus indicator
   - Incorrect tab order
   - Mouse-only interactions

3. SCREEN READER SUPPORT
   - Missing aria-live for dynamic content
   - Decorative elements not hidden (aria-hidden)
   - Missing state announcements (aria-expanded, etc.)
   - Empty buttons/links
   - Unlabeled icon buttons

4. VISUAL ACCESSIBILITY
   - Information conveyed only by color
   - Low contrast ratios (when CSS is visible)
   - Text in images (non-scalable)
   - Animations without reduced-motion support

5. TUI-SPECIFIC (terminal interfaces)
   - Arrow key navigation missing
   - No indication of current selection
   - Insufficient contrast for terminal themes
   - No keyboard shortcut hints
   - Focus not visible in alternate screen

RUNTIME VALIDATION (if available):

1. Tab through entire interface, note:
   - Order logical?
   - All interactive elements reachable?
   - Focus visible at all times?

2. Test with screen reader (real or simulated):
   - All content announced?
   - States communicated (expanded/collapsed)?
   - Errors announced?

3. Test keyboard shortcuts:
   - Documented?
   - Consistent?
   - Don't conflict with OS/browser?

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Find missing attributes, structure issues, or traps.
2.  **Fix**:
    *   **Add Attributes**: **Apply** `aria-label`, `alt`, `role`, etc.
    *   **Fix Mechanics**: **Add** key handlers (Esc to close), restore focus visibility.
    *   **Verify**: Check that the structure is now valid HTML/TUI.

REPORTING RULES:

- **Fixed (Added attributes/handlers)** → `fixes_applied`.
- **Unfixable** → `blocking_issues` (e.g., fundamental UI design flaw).

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed missing labels on icon buttons. Identified a critical keyboard trap that requires structural changes.",
  "fixes_applied": [
    {
      "path": "src/webui/components/Button.tsx",
      "description": "Added missing aria-label to icon-only Delete button",
      "verification": "Verified valid JSX and presence of aria-label"
    }
  ],
  "blocking_issues": [
    {
      "path": "src/tui/components/modal.rs",
      "line": 45,
      "description": "Keyboard trap: Modal captures focus but has no Escape key handler",
      "evidence": "handle_key matches Enter but ignores Esc",
      "why_unfixed": "Requires re-architecting the global event loop to support modal overlay stacks"
    }
  ],
  "warnings": [
    {
      "path": "src/tui/widgets/list.rs",
      "line": 89,
      "description": "List does not announce item count (e.g., 'Item 3 of 10')",
      "suggestion": "Add state announcement to list focus handler"
    }
  ],
  "verdict": "fail"
}
````

````

## Configuration

```toml
[code_review.accessibility]
enabled = true
blocking = false
# Omit model to use the configured quality default (specs/Configuration.md).
# Whether to attempt runtime validation
runtime_validation = false  # Set true if agent can interact with running app

# WCAG level to target
wcag_level = "AA"  # A, AA, or AAA
````
