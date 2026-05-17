# Visual Design Iteration with AI Agents

This guide describes the screenshot-driven loop for Agent Harbor UI work. It is
not a product requirements document. When a UI surface has no PRD, create or
update the PRD first, then use this guide to iterate on the visual execution.

## The Core Loop

1. Make UI changes.
2. Capture screenshots automatically with a headless browser, test runner, or
   UI-specific capture tool.
3. Send screenshots to a review sub-agent with the applicable design brief.
4. Read the text summary, not the raw images, in the main agent context.
5. Fix concrete issues identified in the summary.
6. Repeat until the quality bar is met.

## Why Sub-Agents for Visual Review

Screenshots consume thousands of context tokens. Loading them into the main
agent's context wastes budget and displaces code reasoning capacity.

Delegate screenshot viewing to a disposable sub-agent:

- The sub-agent receives screenshots plus the relevant PRD and design brief.
- It returns a concise text summary, ideally 200-300 words, with specific
  issues and priority fixes.
- The main agent acts on the text summary without keeping image data in its own
  context.
- Each review is independent, which keeps accumulated visual context from
  biasing later reviews.

## Slint Tier-1 Launcher Brief

The Slint launcher must feel like the native, keyboard-first companion to the
WebUI, not a separate product. Its design source material is:

- `specs/Public/WebUI-PRD.md`
- `specs/Public/Design-System/Design-System.md`
- `specs/Public/Design-System/WebUI-Design-Brief.md`
- `specs/Public/Auto-Daemonization.md` and M12 in
  `specs/Public/Auto-Daemonization.status.md`
- `docs/Ask-Expert-Command.md` and `docs/Extending-Chat-Adapters.md` for web
  chat service concepts

Until a dedicated Slint PRD exists, M12 is only an implementation tracker. Do
not treat it as a complete UX/product spec.

### Required Entry Modes

The Slint UI has two shortcut entry modes. They may share one window shell and
allow mode switching after opening, but each shortcut must land directly on the
correct starting screen.

- **Coding task launcher**: opens a screen focused on launching an Agent Harbor
  coding task. The primary action submits a task to the local daemon/Tier-2
  task-launch flow.
- **Web chat launcher**: opens a screen focused on starting a browser-backed AI
  chat prompt. The primary action submits the prompt through the ask-expert /
  chat-adapter path, with support for querying multiple services.

The concrete default keybindings belong in the Slint PRD and implementation
config. The design requirement is that both invocations are first-class and
direct, not one shortcut plus a hidden secondary mode.

### Shared Input Behavior

Both modes use the same core prompt input behavior:

- Multi-line text area with the visual weight and keyboard ergonomics of the
  WebUI task input.
- Enter submits only when that matches the surrounding WebUI/TUI task-entry
  convention; Shift+Enter must reliably insert a newline.
- Paste, long prompts, empty prompts, validation errors, loading, and disabled
  submission states must be visually intentional.
- The input should support mode-specific chips and inline affordances without
  shifting layout when selectors change state.
- Esc dismisses the launcher without losing draft text if the process remains
  resident.

### Coding Task Selectors

The coding task screen needs compact selectors that mirror WebUI task creation:

- Repository selector and branch/base selector.
- Agent multi-selector with fuzzy filtering and recognizable provider/version
  labels.
- Workflow selector for slash workflows once M12e is in scope.
- File/context attachment affordances for `@` file references once M12e is in
  scope.
- Advanced options entry point for execution strategy, limits, sandboxing, and
  launch-time options once M12f is in scope.

The screen should optimize for fast launch from a developer's current context:
prompt first, selectors close to the input, no dashboard-style monitoring chrome.

### Web Chat Selectors

The web chat screen reuses the same prompt input but has different selectors:

- Service multi-selector for querying one or more online chat services in the
  same prompt run. At minimum, reflect the supported ask-expert services
  documented today: ChatGPT, Claude, Gemini, and Grok. Add DeepSeek, Kimi,
  Chat.z.ai, or other adapters only when the implementation exposes them.
- Browser profile/account selector, because authentication state controls which
  services are available.
- Deep research toggle, shown as available/unavailable per selected service.
- Deep think / pro toggle, shown as available/unavailable per selected service.
- Streaming/timeout controls when those are user-relevant and supported by the
  underlying command path.
- Result handling selector if multi-service responses can be viewed
  side-by-side, merged, or summarized.

The selector layout must make fan-out obvious: users should understand which
services will be queried simultaneously before they submit.

### WebUI Alignment Rules

Slint screenshots should be reviewed against the WebUI design system, adapted
for native UI constraints:

- Dark, terminal-inspired, content-first surface.
- Compact density suitable for a launcher, without oversized hero typography or
  marketing-page composition.
- Semantic color mapping: emerald for running/ready, amber for blocked or
  unavailable, cyan for feedback, red for errors, blue for progress, violet for
  research, green for file/context edits, and purple for thinking/pro modes.
- Near-invisible borders and separators. Structure should recede behind prompt
  text, selectors, and status.
- Consistent typography hierarchy across both launcher modes.
- No nested cards. Use panels only where they frame a real tool surface or a
  repeated item.
- Stable dimensions for toolbars, selector chips, icon buttons, and status
  rows so hover, loading, and validation states do not resize the window.
- No one-note palette. The launcher should inherit the WebUI theme tokens rather
  than becoming a separate monochrome theme.

## Automated Screenshot Capture

Set up screenshot automation early:

- Configure headless browser tests, Slint UI tests, or platform diagnostics to
  save screenshots on assertion failure.
- Add a "capture all screens" script that renders key routes or launcher modes.
- Store screenshots in a known directory with predictable names.
- Include viewport size, platform/backend, theme, and mode in the filename, for
  example `slint-task-launcher-800x600-x11-dark.png`.
- Capture empty, filled, validation-error, loading, and unavailable-service
  states for both Slint entry modes.

## Design System Tokens

Use semantic design tokens so sweeping visual changes require modifying tokens,
not many component files:

```css
--color-surface: #ffffff;
--color-text-primary: #1a1a1a;
--spacing-md: 16px;
--radius-card: 8px;
```

Benefits:

- Change one token to update the entire application.
- Dark mode is a token swap, not a rewrite.
- Agents can adjust design systematically instead of hunting through files.
- Slint, WebUI, and TUI surfaces can stay visually aligned even when their
  rendering stacks differ.

## Multi-Screen Consistency

Visual drift across screens is a common agent failure mode. Periodically:

- Capture all screens in a single batch.
- Send the full set to a review sub-agent with the instruction to check
  cross-screen consistency.
- Look for inconsistent spacing, mismatched colors, different button styles,
  selector behavior drift, and different input affordances.
- Fix at the token/component level when possible.

For Slint, always review the coding task and web chat entry modes together.
They should feel like sibling modes of one launcher, with shared input behavior
and clearly different selectors.

## Component Isolation for Visual Testing

Use component isolation tools, Storybook, Ladle, Slint component tests, or an
equivalent harness to:

- Render each component in every meaningful state.
- Catch visual regressions without running the full application.
- Build a visual catalog that serves as living documentation.
- Test edge cases: long text, empty state, error state, loading state,
  unavailable capability, and many selected chips.

## Review Prompt Checklist

When sending screenshots to a visual review sub-agent, include:

- The applicable PRD path.
- The design brief path.
- The screenshot directory and filenames.
- The intended mode: coding task launcher, web chat launcher, or cross-mode
  consistency pass.
- The top workflows the user should be able to complete from the screen.
- An instruction not to accept weak states such as clipped text, invisible focus,
  hidden validation errors, inconsistent tokens, or placeholder-only controls.

For Slint reviews, explicitly ask whether the surface looks aligned with the
WebUI and whether the two shortcut entry modes are visually and functionally
distinct enough.

## When to Stop Iterating

Stop visual iteration when:

- All screens pass the design brief criteria.
- Cross-screen consistency review finds no concrete issues.
- Empty, error, loading, disabled, unavailable, and long-content states look
  intentional.
- The review sub-agent's summary contains only minor or subjective notes.
- Automated screenshot capture and relevant UI tests are committed with the
  implementation.
