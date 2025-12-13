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

```
TOPIC: ACCESSIBILITY (UI/TUI)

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

OUTPUT RULES:

- Provide step-by-step reproduction for issues found
- Propose minimal fix with code snippet
- For runtime findings, include exact navigation path

- Severity:
  - HIGH: Completely inaccessible (keyboard trap, no labels)
  - MEDIUM: Degraded experience (focus not visible, missing states)
  - LOW: Enhancement (could be more accessible)
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: high] **src/tui/components/modal.rs:45** - Keyboard trap
  - Evidence: Modal creates focus but has no escape handling:
    ```rust
    fn handle_key(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Enter => self.confirm(),
            // Missing: KeyCode::Esc => self.close()
            _ => Action::None,
        }
    }
    ```
  - Issue: User can enter modal but not exit with keyboard
  - Fix: Add escape key handler:
    ```rust
    KeyCode::Esc => self.close(),
    ```
  - Repro: Tab to button that opens modal, press Enter, then try Esc

- [SEVERITY: medium] **src/webui/components/Button.tsx:12** - Icon button without label
  - Evidence:
    ```tsx
    <button onClick={onDelete}>
      <TrashIcon />
    </button>
    ```
  - Issue: Screen reader announces nothing meaningful
  - Fix: Add accessible label:
    ```tsx
    <button onClick={onDelete} aria-label="Delete item">
      <TrashIcon aria-hidden="true" />
    </button>
    ```

## Suggestions (non-blocking)

- **src/tui/widgets/list.rs:89** - Consider adding item count announcement
  - Evidence: List shows items but doesn't announce total
  - Enhancement: "Item 3 of 10" style announcement on focus
  - Note: Not blocking, but improves screen reader experience

## Runtime Validation Results (if performed)

**Keyboard Navigation:**

- [PASS] Tab order is logical
- [FAIL] Settings modal is a keyboard trap (see warning above)
- [PASS] All buttons/links are focusable

**Screen Reader (simulated):**

- [WARN] Delete buttons announce only "button" (see warning above)
- [PASS] Form inputs have labels
- [PASS] Errors are announced via aria-live

## Summary

1 high-priority keyboard trap in modal (blocking navigation)
1 medium issue with unlabeled icon buttons
Keyboard navigation otherwise functional
````

## Configuration

```toml
[code_review.accessibility]
enabled = true
blocking = false
model = "haiku"
timeout = "5m"

# Whether to attempt runtime validation
runtime_validation = false  # Set true if agent can interact with running app

# UI frameworks to apply specific checks
frameworks = ["react", "ratatui", "html"]

# WCAG level to target
wcag_level = "AA"  # A, AA, or AAA
```
