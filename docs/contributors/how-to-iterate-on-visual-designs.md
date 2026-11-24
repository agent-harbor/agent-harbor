# Visual Design Iteration with AI Agents

A methodology for iterating on visual design using coding AI agents using screenshot automation and sub-agent review. Applicable to any UI work.

## Prerequisites

This guide assumes you're building UI features following the [How to Add WebUI Features](how-to-add-webui-features.md) process. Step 7 (Storybook) and this visual iteration workflow work together — Storybook provides the screenshots, this workflow provides the review loop.

For the design rules being evaluated against, see:

- [Design-System.md](../../specs/Design-System/Design-System.md) — structural tokens and patterns
- [WebUI-PRD.md](../../specs/WebUI-PRD.md) — product requirements defining what to build

## Overview

The core loop:

1. **Make changes** to the UI code
2. **Capture screenshots** automatically
3. **Send screenshots to a review sub-agent** with a reusable design brief
4. **Read the text summary** (never the raw image) in the main context
5. **Fix issues** identified by the review
6. **Repeat** until the rating meets the bar

This keeps the main conversation context lean (text-only) while getting detailed visual feedback on every iteration.

## Why Sub-Agents for Visual Review

Screenshots are images. Each image consumes thousands of context tokens. If the main agent views screenshots directly, context fills up after 3-4 iterations, forcing compaction or session restarts.

The fix: delegate all screenshot viewing to **disposable sub-agents**. Each sub-agent:

- Receives the screenshot path(s) and a design brief
- Views the image (consuming context in its own isolated window)
- Returns a **concise text summary** (under 200-300 words)
- Is discarded after returning

The main agent only sees the text summary — typically 200-400 tokens instead of 5,000-10,000 per image.

## The Reusable Design Brief

Every review sub-agent receives the same brief file (saved once, read as input tokens — cheaper than output tokens). The brief contains:

1. **What the project is** — one paragraph of context
2. **Design goals** — theme, aesthetic targets, reference tools (e.g., "dark theme like VS Code/Figma")
3. **What to evaluate** — alignment, spacing, color harmony, typography hierarchy, visual weight, professional polish, responsive behavior
4. **How to report** — word limit, structure (overall impression → bullet points → priority fixes), be specific about locations

Example brief structure:

```markdown
# Visual Review Brief

## What You're Reviewing

[One paragraph describing the product and its design goals]

## Design Goals

- [Theme and aesthetic direction]
- [Reference tools or design systems]
- [Key visual properties to maintain]

## What to Evaluate

1. Alignment — consistent edges, centered content, grid adherence
2. Spacing — consistent padding/margins, nothing cramped or loose
3. Color harmony — cohesive palette, no jarring colors
4. Typography — clear hierarchy, readable sizes, consistent weights
5. Visual weight — balanced layout, natural eye flow
6. Professional polish — shipping product vs prototype gap
7. Responsive behavior — sensible adaptation at breakpoints

## How to Report

- Keep under 200 words
- Lead with overall impression (1 sentence)
- List specific issues with locations ("sidebar header: gap too large")
- End with 1-2 highest-priority fixes
- Rate 1-10
```

Save this as a file in the project (e.g., `tools/visual-review-brief.md`). The sub-agent prompt then says: "Read the brief at `tools/visual-review-brief.md`, then view the screenshot at `path/to/screenshot.png`."

**Token economics**: The brief is ~300 words. Reading it from a file costs input tokens. Writing it inline in every sub-agent prompt would cost output tokens (3-5x more expensive). Over 20+ iterations, this adds up.

## Per-Review-Task Design Briefs

The reusable brief above provides baseline evaluation criteria. Each review task should also include a **task-specific brief** that narrows the reviewer's focus:

- **What the screenshots show** — describe the specific page or component state being captured (e.g., "Dashboard with 3 active tasks and 1 completed task in compact tier").
- **Expected UI elements** — list what should be visible: which cards, which status indicators, which panels are open/collapsed. This lets the reviewer flag missing elements.
- **Relevant spec sections** — link to the specific PRD section or design system rule being implemented (e.g., "See WebUI-PRD.md section 3.2 for TaskCard tier logic").
- **What changed since last iteration** — state the delta so the reviewer prioritizes evaluating the new work rather than re-reviewing unchanged areas.

Include the task-specific brief inline in the sub-agent prompt (it's short — 50-100 words). The reusable brief stays as a file reference.

## Multi-Screen Consistency Reviews

Per-page reviews catch issues within a single view but miss inconsistencies across pages. Periodically run a cross-page consistency review:

1. **Capture all affected pages** — dashboard, task details, settings, modals, any page touched by recent changes.
2. **Send ALL screenshots to a single review agent** — one request, all images. The reviewer needs to see everything side by side.
3. **Focus the prompt on cross-page consistency** — same border weights and colors across pages, same text colors for equivalent hierarchy levels, same spacing patterns (card padding, section gaps, sidebar widths).
4. **Flag divergences** — the reviewer should call out any place where two pages handle the same pattern differently (e.g., card borders are `--border-default` on the dashboard but hardcoded `border-white/10` on task details).

This catches drift that accumulates when different pages are iterated independently. Run it after completing work on multiple pages, or before a release.

## Design System Token Audit

After visual polish iterations are complete, audit the codebase for hardcoded colors that bypass design tokens:

1. **Search for hardcoded values** — grep for patterns like `bg-white/`, `border-white/`, `text-white/`, `bg-gray-`, `text-gray-`, `border-gray-`, and raw hex colors in component files.
2. **Replace with semantic tokens** — map each hardcoded value to the appropriate token (e.g., `bg-white/[0.05]` becomes `bg-surface-elevated`, `text-white/30` becomes `text-text-ghost`, `border-white/[0.08]` becomes `border-border-interactive`).
3. **Verify visually** — re-capture screenshots after token migration to confirm the appearance is unchanged.

This ensures that future sweeping visual changes (new theme, adjusted palette) propagate correctly via token updates rather than requiring find-and-replace across hundreds of files.

## Screenshot Automation

The screenshot tool should support:

### Flexible view targeting

```
# Capture all views at all sizes (full regeneration)
./screenshot-tool

# Capture a specific view at a specific size
./screenshot-tool --view component-detail --size wide

# Skip rebuild (just re-capture)
./screenshot-tool --view shell --size wide --no-build
```

### Multiple views for different states

Define named views that set up the UI in specific states before capturing:

```javascript
const views = {
  shell: {
    description: 'Default state',
    setup: async page => {
      /* nothing */
    },
  },
  'component-detail': {
    description: 'Component detail page',
    initialUrl: 'http://localhost:8091/#component-detail',
    setup: async page => {
      /* navigate to component */
    },
  },
  // ...
};
```

### Multiple viewport sizes

```javascript
const sizes = {
  wide: { width: 1920, height: 1080 },
  laptop: { width: 1440, height: 900 },
  tablet: { width: 1024, height: 768 },
  mobile: { width: 375, height: 812 },
};
```

### Cleanup on full regeneration

When regenerating all screenshots (no `--view` or `--size` filter), clean the output directory first. This removes stale screenshots from renamed or deleted views. When targeting specific views, don't clean — only overwrite the targeted files.

### Implementation options

- **Playwright** — best for web apps. Headless browser, flexible selectors, reliable screenshots.
- **Storybook** — if the project uses Storybook, capture story screenshots via Storybook's test runner.
- **Desktop automation** — for native apps, use platform tools (Xcode screenshots, Android emulator capture, or general-purpose tools like `screencapture` on macOS).
- **Paparazzi / Snapshot testing** — for mobile, on-device or emulator snapshot frameworks.

The specific tool doesn't matter — what matters is that the capture is automated, targetable, and produces image files at known paths.

## The Review Loop

### Single-view iteration

For focused work on one view:

```
1. Make code changes
2. Capture: ./screenshot-tool --view shell --size wide --no-build
3. Launch review agent:
   "Read brief at tools/visual-review-brief.md.
    View screenshot at build/screenshots/shell-wide.png.
    This iteration changed [specific thing]. Rate 1-10."
4. Read text summary → decide on fixes
5. Repeat
```

### Multi-view parallel review

When changes affect multiple views, capture all and review in parallel:

```
1. Make code changes
2. Capture all affected views
3. Launch N review agents in parallel (one per view or group)
4. Collect all text summaries
5. Prioritize fixes across all views
6. Apply fixes, re-capture, re-review
```

Parallel review is important — it gives breadth without sequential waiting. A single iteration reviewing 5 views takes the same wall-clock time as reviewing 1.

### What to include in the review prompt

**Always include:**

- Path to the brief file
- Path(s) to the screenshot(s)
- What changed in this iteration (so the reviewer knows what to focus on)
- Word limit

**For first review of a new view:**

- Describe what the view should show
- List expected UI elements

**For follow-up iterations:**

- Reference what the previous review found
- State what was fixed
- Ask whether the fixes landed

### Rating calibration

| Rating | Meaning                                                            |
| ------ | ------------------------------------------------------------------ |
| 1-3    | Broken — missing elements, wrong layout, unstyled                  |
| 4-5    | Functional but rough — correct structure, needs significant polish |
| 6-7    | Good — professional-looking, minor issues remain                   |
| 8-9    | Near-shipping — polished, only nitpicks                            |
| 10     | Perfect — nothing to change                                        |

In practice, reaching 7-8/10 is a good stopping point for most iterations. Pushing to 9-10 has diminishing returns.

## Context Management Tips

- **Never view screenshots in the main context.** Always delegate to sub-agents.
- **Run review agents in the background** when you have other work to do (e.g., writing code for the next view while the previous one is being reviewed).
- **Batch captures** — capture multiple views in one command, then send multiple review agents in parallel.
- **Keep the brief file updated** as the project evolves. If the design direction changes, update the brief once rather than rewriting every prompt.
- **Document workflow preferences in the project repository** so future sessions inherit the process without re-explaining.

## Checklist for New Projects

1. [ ] Create a `tools/visual-review-brief.md` with project-specific design context
2. [ ] Set up screenshot automation (Playwright, Storybook, or platform tool)
3. [ ] Define named views and viewport sizes
4. [ ] Add cleanup-on-full-regen logic
5. [ ] Test the loop: change → capture → review → fix → re-capture
6. [ ] Save the workflow as a feedback memory for the project

## Agent Harbor Implementation

This project's design system and review briefs are at:

- **Shared design system**: `specs/Design-System/Design-System.md`
- **Product briefs**: `specs/Design-System/<Product>-Design-Brief.md`

### Screenshot capture tools

| Target                         | Command                                                         | Output                      |
| ------------------------------ | --------------------------------------------------------------- | --------------------------- |
| **Storybook** (components)     | `just webui-screenshot-stories [--view <name>] [--size <size>]` | `webui/app/screenshots/`    |
| **Electron app** (full app)    | `just electron-screenshot-stories [--size <size>]`              | `electron-app/screenshots/` |
| **Website** (agent-harbor.com) | `cd apps/agent-harbor.com && npx storybook dev -p 6007`         | Port 6007                   |

For the WebUI design campaign, `just webui-screenshot-stories --group <id>`
captures a review group (specs/Design-System/WebUI/README.md; the groups live
in `webui/app/scripts/design-review-groups.ts`): its stories × sizes
(`900`, `1280`, `1600`, `1920`, height 1000) × themes (`dark`, `light`), into
`~/.cache/ah/design-captures/<round>/<group>/<story>-<size>-<theme>.png`
(outside git) with a `manifest.json` (story, size, theme, SHA-256, bytes, git
HEAD). `--sizes`/`--themes` override a group's own, `--round <name>` names the
directory, `--list-groups` and `--dry-run` show what would be captured. Each
capture waits for the story's play function, so popup-open stories (which
click the real trigger) are captured open; PNGs above 400 KB also get a JPEG
review copy.

### Available products

- `WebUI-Design-Brief.md` — Dashboard (task feed, session details), including Electron app
- `Website-Design-Brief.md` — Marketing website (agent-harbor.com)
- `Platform-Design-Brief.md` — Platform (auth, portal, admin)
- `TUI-Design-Brief.md` — Terminal UI
- `Docs-Site-Design-Brief.md` — Documentation site

### Platform stories in Storybook

The Storybook config (`webui/app/.storybook/main.ts`) conditionally includes stories
from the `platform/` git submodule when it is checked out. This means:

- **Agent Harbor team members** (submodule checked out): Storybook shows both core
  dashboard stories and platform stories (auth pages, billing, team management, etc.)
- **Open-source contributors** (submodule not checked out): Storybook shows only
  core dashboard stories. Platform stories are silently excluded.

The detection uses `existsSync()` on `platform/src/` — no build errors or warnings
when the submodule is absent. See [Platform-Commercial.md](../../specs/Platform-Commercial.md)
for which features belong to the platform layer.

### Story health check

Before starting visual iteration, verify all stories render without errors:

```bash
just webui-test-storybook
```

This runs every story in a headless Playwright browser and checks for:

- Render failures (component throws during mount)
- Console errors emitted during rendering

Stories can opt out of specific checks with tags:

- `skip-test` — skip the story entirely
- `skip-console-errors` — allow console.error() without failing

Run this after any batch of changes to catch regressions early, before spending
time on visual review.

### Quick start — Storybook (component-level)

1. Start Storybook: `just webui-storybook`
2. Capture: `just webui-screenshot-stories --view portal-team --size desktop`
3. Review: Launch sub-agent with Design-System.md + WebUI-Design-Brief.md + screenshot path

### Quick start — Electron app (full app with OS integration)

The Electron app draws the whole window and lets the OS window controls be drawn over the
WebUI's top bar (the Window Controls Overlay): the traffic lights at the top-left on macOS,
minimize / maximize / close at the top-right on Windows and Linux (on Linux Electron draws
them). The `gui.windowFrame` setting (`auto`, `overlay`, `native`) and a Linux tiling WM keep
the native frame instead (specs/Agent-Harbor-GUI.md § Window Management). Storybook's
`windowControls` global (`macos`, `windows`, `linux-right`, `linux-left`) previews each OS
with the production safe area; the real window still needs a look on each OS.

1. Build: `just manual-test-electron` (mock mode) or `just manual-test-electron-production`
2. Capture: `just electron-screenshot-stories --size desktop`
3. Review: Launch sub-agent with Design-System.md + WebUI-Design-Brief.md + screenshot path

The Electron screenshot script supports two capture modes:

- `--web-only` — captures just the web content (same as Storybook, useful for comparison)
- `--native-only` — captures the full window including OS title bar and decorations

### What Electron adds to visual review

When reviewing Electron screenshots, additionally evaluate:

- **Title bar integration** — does the content blend naturally with the OS window chrome?
- **Window padding** — is there adequate spacing between content and window edges?
- **Scroll behavior** — does scrollable content interact correctly with the window frame?
- **Focus states** — do focus rings extend to the window boundary or stay inset?
- **Resize behavior** — at different window sizes, does the layout adapt without clipping?

### Figma design reference

The light theme design source lives in Figma. See
[Theme-Light-Figma.md](../../specs/Design-System/Theme-Light-Figma.md) for
file key, key frame node IDs, and MCP tool commands for extracting live design context.

When comparing implementation screenshots against the design, pull the latest Figma
screenshot using `mcp__plugin_figma_figma__get_screenshot` and send both to the
review sub-agent for side-by-side comparison.
