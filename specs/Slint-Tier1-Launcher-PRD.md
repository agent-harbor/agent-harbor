# Slint Tier-1 Launcher PRD

## Product Summary

The Slint Tier-1 Launcher is the native, keyboard-first entry point for starting
Agent Harbor work without opening the full WebUI. It runs as the lightweight
Tier-1 desktop process described by [Auto-Daemonization.md](Auto-Daemonization.md)
and forwards launches to the unified Tier-2 daemon. It must feel like the native
companion to the [WebUI](WebUI-PRD.md), not a separate product.

The launcher has two direct shortcut entry modes:

- **Coding task launcher**: starts an Agent Harbor coding task.
- **Web chat launcher**: starts a browser-backed AI chat prompt through the
  ask-expert / chat-adapter path.

Both modes share the same prompt input behavior. They differ in their selector
surfaces and launch destination.

The same Tier-1 process also owns global audio entry for the Manager Agent:
a configurable hold-to-talk shortcut and an optional always-on leader-keyword
mode. These audio paths are entry points into the existing
[Voice Channel](Voice-Channel.md) / `ah task --voice-input` pipeline, not a
separate transcription or routing implementation.

## Related Documents

- **Design system**: [Design-System.md](Design-System/Design-System.md) -
  semantic tokens, typography, spacing, component conventions.
- **Slint design brief**:
  [Slint-Tier1-Launcher-Design-Brief.md](Design-System/Slint-Tier1-Launcher-Design-Brief.md) -
  screenshot review criteria for the native launcher.
- **WebUI PRD**: [WebUI-PRD.md](WebUI-PRD.md) - primary visual and workflow
  reference for task creation.
- **WebUI design brief**:
  [WebUI-Design-Brief.md](Design-System/WebUI-Design-Brief.md) - visual
  alignment target.
- **Visual design iteration**:
  [Visual-Design-Iteration.md](../../ah-lib/guides/Visual-Design-Iteration.md) -
  screenshot-driven review loop.
- **Linux audio/shortcut research**:
  [Linux-Desktop-Audio-Entry.md](../docs/research/Linux-Desktop-Audio-Entry.md) -
  X11, Wayland portal, CPAL, and memory measurement findings.
- **macOS/Windows audio backlog**:
  [Desktop-Audio-Platform-Backlog.md](../docs/research/Desktop-Audio-Platform-Backlog.md) -
  remaining non-Linux shortcut, microphone, tray, and footprint work for M12i.
- **Tier-1/Tier-2 architecture**:
  [Auto-Daemonization.md](Auto-Daemonization.md) and
  [Auto-Daemonization.status.md](../milestones/Auto-Daemonization.status.md) - daemon and M12
  implementation tracker.
- **Web chat command path**:
  [Ask-Expert-Command.md](../../docs/Ask-Expert-Command.md) - supported service,
  profile, streaming, and timeout concepts.
- **Chat adapter capabilities**:
  [Extending-Chat-Adapters.md](../../docs/Extending-Chat-Adapters.md) - adapter
  feature and capability model.
- **Prompt input reference**:
  [Task-Entry-TUI-PRD.md](Task-Entry-TUI-PRD.md) - keyboard behavior and
  autocomplete conventions to preserve where they apply.

## Goals

- Provide two first-class shortcut entry paths, each landing directly on the
  correct mode rather than hiding one mode behind the other.
- Make coding-task launch faster than opening the WebUI while preserving the
  same launch semantics and validation expectations.
- Make multi-service web chat fanout obvious before submission.
- Let the user send a voice message to the Manager Agent without opening the
  full WebUI, while preserving the same audio processing semantics as
  `ah task --voice-input` and `ah task --voice-prompt-file`.
- Reuse WebUI visual language: dark terminal-inspired surfaces, compact density,
  semantic status colors, subtle borders, and polished developer-tool
  typography.
- Keep the launcher resident and event-driven so hidden idle CPU stays near zero
  and hotkey-to-visible remains within the M12 performance budget.
- Build the UI through testable view-models and Slint components so remaining
  M12 milestones can add selectors, validation, submission, tray behavior, and
  polish without redesigning the product.

## Non-Goals

- Replacing the WebUI dashboard, session details page, or activity timeline.
- Providing a full chat history browser. The launcher starts web chat requests
  and exposes launch/result handling state; long-term browsing belongs to the
  service UI or a later Agent Harbor surface.
- Replacing the CLI. The launcher is a fast native entry point over the same
  daemon and command-path capabilities.
- Claiming support for services, deep research, deep think/pro modes, streaming,
  or result handling that the underlying adapters do not expose.

## Users

- **Developer/operator**: launches coding tasks repeatedly from the keyboard and
  expects repo, branch, agent, workflow, and context defaults to be right.
- **Research user**: submits one prompt to one or more authenticated web chat
  services and needs to understand which accounts and capabilities will be used.
- **Power user**: configures shortcuts, browser profiles, defaults, and advanced
  launch options while expecting the launcher to stay small and fast.

## Entry Modes

Each mode has a direct shortcut and can also be reached from the other mode after
the window opens. The concrete default keybindings are implementation
configuration, but acceptance requires two independent invocations:

| Entry mode      | Required landing state                                      | Primary action                     |
| --------------- | ----------------------------------------------------------- | ---------------------------------- |
| Coding task     | Prompt focused, coding selectors visible                    | Launch Agent Harbor coding task    |
| Web chat prompt | Prompt focused, web chat selectors and fanout state visible | Submit prompt to selected services |

Mode switching must preserve the current prompt text. Selectors are mode-local:
switching from coding to web chat must not leak agent/repo choices into service
choices, and switching back must restore the coding selections from the current
draft.

## Audio Entry Modes

Audio entry is global and does not require the launcher window to be visible.
It routes user speech to the Manager Agent through the existing voice pipeline.

### Hold-To-Talk Shortcut

- A configurable global hold-to-talk shortcut starts microphone capture on key
  down and finalizes capture on key up.
- The finalized audio message is processed exactly like `ah task --voice-input`
  or `ah task --voice-prompt-file`: recording/audio normalization,
  transcription, domain correction, intent parsing, and Manager Agent routing
  must use the shared Agent Harbor voice/task path. Tier-1 must not maintain a
  divergent transcription path or a second intent parser.
- Very short captures, empty/silent captures, microphone-denied errors,
  transcription failures, daemon startup failures, and Manager Agent routing
  failures surface as explicit errors in the tray/menu state and optional
  launcher status, without losing the captured audio until the retry/discard
  decision is made.
- Hold-to-talk is inactive while conflicting secure input states are detected,
  while another capture is in progress, or while the configured shortcut cannot
  be registered. Diagnostics must explain the conflict.

### Always-On Leader Keyword

- Always-on audio is opt-in and disabled by default.
- When enabled, the listener waits for a configurable leader phrase of the form
  `<leader>, please ...`. The default leader is `Harbor`, producing
  `Harbor, please ...`.
- Users can configure the leader token to match the name they use for their
  Manager Agent, for example `Jarvis, please ...`. The spoken prefix is removed
  before the remainder is sent to the Manager Agent.
- The system captures from leader-keyword detection until end-of-transmission:
  explicit silence timeout, max-duration bound, user cancellation, or transport
  failure.
- Always-on mode must be privacy-visible: the tray/menu exposes that the
  microphone listener is enabled, and the active audio overlay appears after
  keyword detection until the transmission has been acknowledged, failed, or
  cancelled.
- The normal resident Tier-1 memory budget applies with always-on disabled.
  Always-on mode must report its additional RSS, idle CPU, thread, and audio
  device costs separately and must not load ASR/TTS or large semantic-index
  models into the baseline resident launcher.

### Audio Tray State

- While hold-to-talk is recording, processing, or transmitting, the tray icon
  changes state.
- After a leader keyword is detected, the same active audio state remains visible
  until the transmission is over.
- The audio state is rendered as an additive overlay over the existing AH
  constellation/stat icon rather than replacing the underlying status graphic.
  The transition into and out of audio mode should be soft: brief cross-fade,
  restrained pulse, or another tokenized animation that reads as the same design
  family as the WebUI and Slint launcher.
- The overlay states are model-backed: idle, listening-enabled, capturing,
  processing, transmitting, sent, cancelled, and failed.
- Automated rendering tests must cover non-empty output and state distinction for
  the audio overlays; visual review captures must include the active
  hold-to-talk state and the leader-keyword active state.

## Shared Launcher Shell

The window is a compact native launcher, not a dashboard:

- Default starting size follows M12's current 800x600 target unless platform
  constraints require a documented adjustment.
- Prompt input is the dominant element.
- Selectors sit close to the prompt and use stable dimensions so chips,
  validation states, hover states, and loading states do not resize the window.
- A small status/footer row exposes submission state, shortcut hints, and daemon
  or service availability.
- The shell dismisses on Esc, focus loss where platform-appropriate, or repeated
  hotkey activation, while preserving draft text as long as the process remains
  resident.
- The shell must not include dashboard monitoring chrome, marketing content,
  hero typography, or nested card layouts.

## Shared Prompt Input Behavior

Both modes use one prompt input component and one prompt view-model contract:

- Multi-line text area with placeholder text, selection, paste, undo/redo,
  long-prompt scrolling, and predictable focus.
- `Shift+Enter` inserts a newline. `Enter` submits only when the active mode and
  current focus state match Agent Harbor task-entry conventions.
- Empty prompts, whitespace-only prompts, too-long prompts, unavailable launch
  targets, daemon failures, and adapter failures render explicit validation
  states and do not silently dismiss the window.
- Draft text survives mode switching and launcher hide/show while the process is
  resident.
- Autocomplete affordances may add mode-specific chips or popups without
  shifting the prompt layout.
- Loading and disabled states are visually intentional and keyboard reachable.

## Coding Task Mode

Coding task mode launches Agent Harbor coding tasks through the Tier-2 daemon.
It inherits task creation semantics from the WebUI and TUI task-entry specs while
optimizing for quick launch from the user's current context.

### Required Selectors

- **Repository selector**: fuzzy searchable; shows repo name, local path or
  remote identity, availability, and validation state.
- **Branch/base selector**: tied to the selected repo; supports current branch,
  recent branches, and validation feedback.
- **Agent multi-selector**: supports selecting multiple agents, visible counts,
  provider/version labels, fuzzy filtering, keyboard navigation, and disabled
  unavailable agents.
- **Workflow selector**: supports slash workflow selection when M12e workflow
  autocomplete is in scope.
- **File/context references**: supports `@` file references and attached context
  chips when M12e file autocomplete is in scope.
- **Advanced launch options**: exposes execution strategy, limits, sandboxing,
  delivery/review behavior, and other launch-time options as they become
  available in M12f and the underlying daemon RPC.

### Coding Launch Behavior

- The primary action constructs the same logical task launch request the WebUI
  would construct for equivalent selections.
- Submission calls `ensure_daemon_running`, uses the control-socket RPC, and
  reports daemon startup, launch progress, success, and failure in the launcher.
- On success, the default behavior is to close or hide the launcher after the
  request is accepted. Follow-up monitoring belongs to the WebUI/TUI unless a
  later spec adds native monitoring.
- On failure, the launcher stays open, preserves the prompt and selections, and
  shows a concise error with a retry path.

## Web Chat Mode

Web chat mode starts browser-backed AI chat prompts using the ask-expert /
chat-adapter infrastructure. It is optimized for fanout: the user should see
which services and accounts will receive the prompt before submission.

### Required Selectors

- **Service multi-selector**: supports selecting one or more services. The
  initial service set must reflect what the implementation exposes, with the
  current documented baseline of ChatGPT, Claude, Gemini, and Grok from
  [Ask-Expert-Command.md](../../docs/Ask-Expert-Command.md). Additional
  services such as DeepSeek, Kimi, or Chat.z.ai appear only after adapters expose
  them.
- **Browser profile/account selector**: selects the authenticated browser
  profile used for service access and shows account/auth availability where it
  can be detected.
- **Deep research toggle**: available, unavailable, or unsupported per selected
  service.
- **Deep think/pro toggle**: available, unavailable, or unsupported per selected
  service/model/account.
- **Capability/status row**: summarizes selected service availability,
  authentication state, feature support, and known limitations.
- **Streaming/timeout controls**: exposed when supported by the underlying
  command or adapter path and relevant to the user.
- **Result handling selector**: exposed when multi-service results can be shown
  side-by-side, merged, summarized, copied, or opened in service tabs.

### Web Chat Launch Behavior

- Single-service submission maps to the current ask-expert command semantics:
  prompt, service, browser profile, timeout, and streaming option.
- Multi-service submission fans out to all selected services where the
  implementation supports it. If fanout is not implemented yet, the UI must not
  imply simultaneous service execution.
- The launcher must distinguish service unavailable, profile unauthenticated,
  capability unsupported, timeout, streaming failure, and final result failure.
- For partial fanout success, the UI keeps successful results and marks failed
  services individually.
- Result handling must not lose data: responses should remain available until
  copied, opened, saved, or dismissed by an explicit user action.

## Capability Model

The launcher view-model should represent capabilities rather than hardcoding
assumptions in Slint markup:

- `ServiceAvailability`: available, unauthenticated, unavailable, unknown.
- `ServiceCapability`: deep research, deep think/pro, streaming, timeout,
  model selection, result export, chat history.
- `SelectionState`: selected, disabled, unavailable, unsupported, loading.
- `LaunchState`: idle, validating, starting daemon, submitting, streaming,
  succeeded, partially succeeded, failed.

This model keeps the UI honest as chat adapters and coding launch options grow.

## Visual Requirements

The launcher inherits the WebUI design language through the design system and
the dedicated [Slint design brief](Design-System/Slint-Tier1-Launcher-Design-Brief.md):

- Dark, terminal-inspired, content-first surface.
- Compact density suitable for a launcher.
- Near-invisible borders and separators.
- Semantic color mapping: emerald for ready/running, amber for blocked or
  unavailable, cyan for feedback, red for errors, blue for progress, violet for
  research, green for file/context edits, purple for thinking/pro modes.
- Stable typography hierarchy across both modes.
- No nested cards and no decorative gradients/orbs.
- Token-driven colors, spacing, radii, and type decisions adapted to Slint.

## Keyboard and Accessibility Requirements

- Opening either shortcut focuses the prompt.
- Tab/Shift+Tab move through selectors and action buttons in a stable order.
- Arrow keys navigate selector lists and selected chips without trapping focus.
- Esc closes popups first, then dismisses the launcher.
- Enter activates the focused selector item or submits when the prompt/action
  state says submission is valid.
- All controls have accessible names and state descriptions in the Slint
  accessibility tree where the platform backend supports them.
- Focus rings must be visible in keyboard navigation and subdued for pointer
  interaction, consistent with the WebUI design system.
- Platform hotkey diagnostics must explain registration failures, conflicts, and
  permission problems without crashing the launcher.

## Configuration and Defaults

- Direct mode shortcuts are configurable.
- Hold-to-talk shortcut, always-on enabled/disabled state, leader token, leader
  suffix, silence timeout, max capture duration, microphone device, and
  audio-save policy are configurable. Microphone selection uses explicit
  `default`, `id:<device-id>`, or `name:<device-name>` forms.
- Last-used coding selections and web chat selections are remembered separately.
- Defaults can come from repo context, Agent Harbor config, browser-profile
  config, or daemon state, but the UI must show the selected effective value.
- Config paths and writes must respect the user's Nix-managed environment:
  source-controlled dotfiles are edited through their source repo, not by
  writing directly into read-only symlinks under `~/.config`.

## M12 Implementation Alignment

This PRD is the product source for the remaining M12 Slint UI work. It does not
mark any M12c-M12h item complete.

- **M12c**: platform window/hotkey behavior must preserve direct mode entry and
  diagnostics.
- **M12d**: rich textarea, repo/branch selector, and agent multi-selector are
  the coding-mode skeleton; web chat mode must get an equivalent selector
  skeleton before visual polish is considered complete.
- **M12e**: `@` files, `/` workflows, validation states, and ghost text apply to
  coding mode; capability validation applies to web chat mode.
- **M12f**: advanced options and submission flow must cover coding task launch
  and web chat submission paths without weakening error handling.
- **M12g**: tray/menu behavior must expose both direct entry modes.
- **M12h**: polish must be reviewed across both modes and all meaningful states.
- **M12i**: audio entry must add hold-to-talk, optional leader-keyword mode, and
  additive tray audio overlays without regressing the Tier-1 resident-memory
  budget or duplicating the `ah task --voice-input` pipeline.

## Testing and Acceptance Strategy

The launcher is not accepted with manual screenshot inspection alone.

- **Automated screenshot capture**:
  - Add a deterministic capture path for both entry modes.
  - Capture empty, filled, validation-error, loading, unavailable-service,
    partial-fanout, and success states.
  - Include platform/backend, size, mode, theme, and state in filenames.
  - Review screenshots against
    [Slint-Tier1-Launcher-Design-Brief.md](Design-System/Slint-Tier1-Launcher-Design-Brief.md)
    and the WebUI design brief.
- **Slint component tests**:
  - Cover prompt focus, newline/submission behavior, selector navigation,
    selected-chip rendering, validation states, mode switching, and popup
    dismissal.
  - Use Slint's testing backend where possible and avoid ignored tests.
- **View-model tests**:
  - Cover coding launch request construction, web chat fanout request
    construction, capability aggregation, profile/auth state, partial success,
    timeout/error mapping, and draft preservation.
  - Test edge cases with no selected service/agent, many selected chips, long
    prompts, unavailable capabilities, and daemon/adapter failures.
- **Platform hotkey diagnostics**:
  - Keep M12 hotkey and TTFP diagnostics for Linux X11/Wayland and macOS.
  - Add explicit failure assertions for shortcut conflicts, registration
    failure, permission issues, and hidden-window idle CPU.
- **Integration tests**:
  - Coding mode uses in-process Tier-2 daemon/RPC fixtures where possible.
  - Web chat mode uses adapter/test doubles rather than live service accounts.
  - Multi-service tests assert per-service result handling, not only aggregate
    success.
- **Quality gate**:
  - No ignored tests, weak assertions, or graceful-skip patterns for required
    behavior.
  - Failures should write full logs/screenshots to files and print only paths
    and sizes, matching project test-output guidance.
