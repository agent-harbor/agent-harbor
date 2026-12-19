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

Use the dedicated product and visual review docs as the source of truth:

- `specs/Slint-Tier1-Launcher-PRD.md`
- `specs/Design-System/Slint-Tier1-Launcher-Design-Brief.md`
- `specs/Design-System/Design-System.md`
- `specs/Design-System/WebUI-Design-Brief.md`

Track implementation in the [Slint Tray and Launcher plan](../../milestones/2026-11-18-Slint-Tray-and-Launcher.milestones.org). The [archived Auto-Daemonization record](../../docs/archive/milestone-status/Auto-Daemonization.md) retains the M12 evidence.

## Automated Screenshot Capture

Set up screenshot automation early:

- Configure headless browser tests, Slint UI tests, or platform diagnostics to
  save screenshots on assertion failure.
- Add a "capture all screens" script that renders key routes or launcher modes.
- Store screenshots in a known directory with predictable names.
- Include viewport size, platform/backend, theme, and mode in the filename, for
  example `slint-coding-filled-640x158-x11-dark.png` (the launcher's height
  follows its content, so the height varies by state).
- Capture empty, filled, validation-error, loading, and unavailable-service
  states for both Slint entry modes.

For the Slint Tier-1 launcher, use the checked-in capture target:

```bash
just launcher-screenshot-stories
```

The target writes the full coding-task and web-chat screenshot matrix to
`target/visual-captures/launcher` by default. To capture into a different
directory, pass it explicitly:

```bash
just launcher-screenshot-stories target/visual-captures/launcher-review
```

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

### Review groups

Consistency is often judged between specific stories rather than across
everything at once, so the unit of review is a **review group**: a named set of
stories, viewport sizes and themes sent to one reviewer in one request, side
by side. A design brief defines its groups, and some groups span surfaces.
Typical groups:

- all popups and overlays of a product (one elevation, border, radius, padding
  and type scale);
- pages that share a shell (the same top bar, status bar and sidebars);
- sibling panels that must align (header and tab heights, filter boxes, row
  rhythm);
- one component in all its contexts (an indicator, avatar, button or input
  wherever it appears);
- every state of one surface (empty, loading, error, long content, narrow,
  wide);
- the same story in each theme.

A finding about a group is fixed at the shared token or component level, and
the whole group is captured and reviewed again, not only the story that showed
it.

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

Also stop when a round resolves none of the previous round's concrete notes, or
when only notes remain that the reviewer raised and then reversed: present the
best version with its remaining notes and let the developer decide.

The agentic design campaign also caps review rounds per concept (`--max-rounds`,
[`workflows/design/campaign.md`](../workflows/design/campaign.md)), for a reviewer that
never converges.
