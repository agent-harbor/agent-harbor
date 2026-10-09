# Slint Tier-1 Launcher — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) first. The Slint
launcher uses native Slint components, but it must be reviewed against the same
semantic palette, spacing discipline, and product tone as the WebUI. Also read
[WebUI-Design-Brief.md](WebUI-Design-Brief.md).

## What You're Reviewing

The Agent Harbor Slint Tier-1 Launcher: a native, keyboard-first shortcut window
for launching coding tasks and web chat prompts. It should feel like the compact
native companion to the WebUI, not a separate app or a marketing surface.

## Required Screens

- **Coding task launcher**: the composer with the agents chip, `@`/`/`
  autocomplete, mention chips, the agents picker, and the options panel with
  its repository and branch pickers.
- **Web chat launcher**: the composer with services and profile chips,
  `@service`/`/capability` autocomplete, the services panel (services plus
  capability switches), and the chat options panel.
- **Both themes**: every screen in dark and light.
- **Audio tray entry**: tray icon states for hold-to-talk capture and
  leader-keyword-triggered capture, using an additive audio overlay rather than
  replacing the existing AH constellation/stat graphic.

Review both modes together. They should look like sibling modes of one launcher,
with shared prompt behavior and clearly different selector surfaces.

## Design Principles

1. **Minimal composer**: One prompt box, one slim toolbar, and panels only on
   demand, in line with current LLM chat and agent composers. Nothing that is
   not needed for the next keystroke is permanently visible.
2. **Prompt first**: The prompt is the dominant element. Effective selections
   show as toolbar chips; mentions the launcher understood show as chips under
   the prompt.
3. **Fanout clarity**: In web chat mode, selected services and their
   availability/capabilities must be obvious before submission.
4. **Stable compactness**: The window keeps its width and grows downward with
   content; the prompt and toolbar never jump. Hover and focus states do not
   change sizes.
5. **Honest capability states**: Unsupported, unavailable, unauthenticated, and
   loading states must look distinct without becoming loud.

## Evaluation Criteria

1. **Mode clarity** - Coding task and web chat modes are immediately
   distinguishable, and direct-entry screenshots show the correct mode focused.
2. **WebUI alignment** - Typography, surfaces and borders feel aligned with the
   WebUI design brief; color stays neutral with one accent.
3. **Input ergonomics** - Prompt text, placeholder, cursor/focus state, long
   prompt handling, and validation messages look intentional.
4. **Selector density** - Toolbar chips, autocomplete rows and panel rows are
   compact, legible, and keyboard-oriented.
5. **Fanout readability** - Multi-service selection shows exactly which services
   will be queried and which capabilities are active or unavailable.
6. **State polish** - Empty, filled, disabled, loading, error, unavailable, and
   partial-success states are all professional and readable.
7. **Native polish** - The Slint window looks crisp on high-DPI displays, has
   a stable width, and does not show placeholder-only controls.
8. **Audio state continuity** - Hold-to-talk and leader-keyword audio states
   transition softly from the standard tray/stat visual into the active audio
   overlay and back, without losing the underlying Agent Harbor identity.

## Color Semantics

Neutral surfaces with one accent, in dark and light themes that follow the
system appearance:

- Accent: focus, the highlighted row, understood mentions, enabled switches,
  toolbar chips whose value comes from prompt mentions.
- Red: validation and launch failures.
- Amber: warnings and sign-in needed.

No other status colors. Text hierarchy uses three neutral levels (primary,
muted, faint).

## What to Avoid

- Dashboard monitoring chrome inside the launcher.
- Nested cards or card-heavy landing-page composition.
- Oversized hero typography.
- Decorative gradients, blobs, or SVG illustrations.
- Controls that imply unsupported services, capabilities, streaming, fanout, or
  result handling.
- Audio indicators that hide whether capture is active, imply always-on mode is
  enabled when it is not, or replace the tray icon with an unrelated microphone
  badge instead of an Agent Harbor overlay.
- Hidden validation errors, clipped text, invisible focus, or mode switches that
  lose prompt text.

## How to Report

Under 250 words. Lead with the overall impression, then list concrete issues by
mode and control location. End with the top 3 fixes and rate 1-10.

## See Also

- [Slint-Tier1-Launcher-PRD.md](../Slint-Tier1-Launcher-PRD.md) - product and
  interaction requirements.
- [WebUI-PRD.md](../WebUI-PRD.md) - task creation and WebUI alignment source.
- [Visual-Design-Iteration.md](../../ah-lib/guides/Visual-Design-Iteration.md)
  - screenshot-driven review workflow.
