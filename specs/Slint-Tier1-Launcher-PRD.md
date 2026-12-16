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
[Voice Transcription](Voice-Transcription.md) / `ah task --voice-input` pipeline, not a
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
  [Visual-Design-Iteration.md](../ah-lib/guides/Visual-Design-Iteration.md) -
  screenshot-driven review loop.
- **Linux audio/shortcut research**:
  [Linux-Desktop-Audio-Entry.md](../docs/research/Linux-Desktop-Audio-Entry.md) -
  X11, Wayland portal, CPAL, and memory measurement findings.
- **macOS/Windows audio backlog**:
  [Desktop-Audio-Platform-Backlog.md](../docs/research/Desktop-Audio-Platform-Backlog.md) -
  remaining non-Linux shortcut, microphone, tray, and footprint work for M12i.
- **Tier-1/Tier-2 architecture**:
  [Auto-Daemonization.md](Auto-Daemonization.md) and
  [Auto-Daemonization.status.md](../docs/archive/milestone-status/Auto-Daemonization.md) - daemon and M12
  implementation tracker.
- **Web chat command path**:
  [Ask-Expert-Command.md](../docs/Ask-Expert-Command.md) - supported service,
  profile, streaming, and timeout concepts.
- **Chat adapter capabilities**:
  [Extending-Chat-Adapters.md](../docs/Extending-Chat-Adapters.md) - adapter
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
- Keep the surface minimal: a single composer whose secondary choices are
  reachable from the keyboard and prompt sigils instead of always-visible
  lists. Share the WebUI's compact density, subtle borders and polished
  developer-tool typography.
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

| Entry mode      | Required landing state                                        | Primary action                     |
| --------------- | ------------------------------------------------------------- | ---------------------------------- |
| Coding task     | Prompt focused, effective agent selection in the toolbar      | Launch Agent Harbor coding task    |
| Web chat prompt | Prompt focused, effective services and profile in the toolbar | Submit prompt to selected services |

Mode switching must preserve the current prompt text. Selectors are mode-local:
switching from coding to web chat must not leak agent/repo choices into service
choices, and switching back must restore the coding selections from the current
draft.

## Audio Entry Modes

Audio entry is global and does not require the launcher window to be visible.
Hold-to-talk dictates into the launcher composer; the always-on leader keyword
sends a request to the Manager Agent, or feedback to a focused waiting session,
after a read-back. The modes, the wake phrase, the Manager name and enrollment
are specified in [Voice Activation](Voice-Activation.md); the speech then goes
through [Voice Transcription](Voice-Transcription.md),
[Voice Read-Back](Voice-Read-Back.md) and
[Voice Dictation Intents](Voice-Dictation-Intents.md). This section specifies
the launcher's UX for them (approved 2026-11-21 by Zahary Karadjov).

### Hold-To-Talk Shortcut

- A configurable global hold-to-talk shortcut starts microphone capture on key
  down and finalizes capture on key up. Holding the composer's microphone
  button does the same.
- Hold-to-talk is dictation. Pressing it shows the launcher with an active
  capture row; on release the transcript is appended to the composer prompt,
  where it can be edited, combined with `@`/`/` mentions, and sent with Enter.
  Nothing is sent to the Manager Agent until the user submits. The composer is
  the read-back: the appended transcript shows each correction marked, with the
  original on hover, and a low-confidence correction as a choice. Enter is the
  OK.
- Transcription uses the shared voice/task path:
  `ah task create --voice-prompt-file <wav> --print-voice-prompt` runs the same
  normalization, transcription and domain correction as
  `ah task create --voice-prompt-file`, prints the prompt, and exits without
  creating a task. Tier-1 must not maintain a divergent transcription path, and
  the resident launcher loads no ASR model.
- Very short captures, empty/silent captures, microphone-denied errors, and
  transcription failures surface as explicit errors in the tray/menu state and optional
  launcher status, without losing the captured audio until the retry/discard
  decision is made.
- Hold-to-talk is inactive while conflicting secure input states are detected,
  while another capture is in progress, or while the configured shortcut cannot
  be registered. Diagnostics must explain the conflict.

### Always-On Leader Keyword

Approved, not built (operator, 2026-11-18): the `NoManagerName` gate ships
first, before the keyword spotter, so no listener runs without a Manager name;
the audit must also find out why a default launch started the listener. The
wake phrase, the keyword spotter and the per-workspace names below are
planned (Manager naming decisions MN-Q1, MN-Q2 and MN-Q8, approved 2026-11-03 by
Zahary Karadjov;
[Voice-Activation.md → Manager Name, Wake Detection and Voice Enrollment](Voice-Activation.md#manager-name-and-voice-enrollment)).
Today the listener waits for `<leader>, please ...` with the built-in leader
`Harbor` and transcribes every utterance.

- Always-on audio is opt-in and disabled by default. Onboarding offers it,
  unchecked, after the user names the Manager.
- When enabled, the listener waits for the Manager's name at the start of an
  utterance, `{name}, ...` (for example, a user who named the Manager Vega
  says `Vega, run the tests`). The name is the leader token the user chooses
  in onboarding, from a Category and a Name dropdown or by typing one. The
  picker opens with a default selection the user must confirm (MN-Q18); the
  leader has no configuration default and no fallback, and `Harbor` is never
  one. Until a name is chosen the listener does not run. An optional leader
  suffix (empty by default) makes the listener require a word after the name,
  such as `Vega, please ...`. The spoken prefix is removed, and the remainder
  is to be read back in the active audio overlay (the corrected text and the
  understood action, spoken when the launcher is hidden) before it is sent; the
  user's OK sends it, a correction amends it, and silence or cancel sends
  nothing ([Voice Read-Back](Voice-Read-Back.md)). Where it goes is
  [Voice Activation → Always-On Listening](Voice-Activation.md#always-on-listening).
  It is sent only when a person confirms it on the device (**Ambient
  requests run only on a person's confirm**, below).
- Each workspace may give its Manager its own name. The listener listens for
  every workspace's name at once and sends an utterance to the Manager of the
  workspace whose name opened it; two workspaces may not share a name
  ([Voice-Activation.md → Several Manager names](Voice-Activation.md#several-manager-names)).
- The system captures from leader-keyword detection until end-of-transmission:
  explicit silence timeout, max-duration bound, user cancellation, or transport
  failure.
- Always-on mode must be privacy-visible: the tray/menu exposes that the
  microphone listener is enabled, and the active audio overlay appears after
  keyword detection until the transmission has been acknowledged, failed, or
  cancelled.
- The tray menu's **Listen for "<leader>"** check item turns the
  listener on and off at runtime. The choice is the resident-mode key
  `background.always-on-voice` in the user's configuration, so it survives
  restarts; a system-enforced value pins the item (shown as "managed").
  `--always-on-audio` / `AH_BACKGROUND_ALWAYS_ON_AUDIO` override the saved
  choice for one run. While no workspace has a Manager name, the item reads
  **Listen for your Manager's name**, is shown disabled, and clicking it opens
  the naming step (Settings → Voice) instead of switching the listener on; the
  mode reports `ModeUnavailable::NoManagerName`, rendered "Name your Manager
  first" (MN-Q14, decided 2026-11-04 by Zahary Karadjov;
  [Voice-Activation.md → Before a name is chosen](Voice-Activation.md#before-a-name-is-chosen)).
- Detection: voice activity splits the microphone stream into utterances. An
  open-vocabulary keyword spotter (sherpa-onnx KWS, the 3.3M-parameter
  gigaspeech model, in the prototypes) checks each utterance for the names, and
  a hit counts only when the name starts within 0.5 s of the utterance's speech
  onset (the onset rule). Only an utterance that passes both is handed to
  `ah task create --voice-prompt-file <wav> --print-voice-prompt`, which
  transcribes it with the shared pipeline, prints the transcript and creates
  nothing. The listener strips the name itself (`ah_voice::leader`, a parser
  that never implies a commit); a transcript that does not open with the name
  is dropped. The background process loads the spotter but no ASR model.
  Matching
  (`ah_voice::leader`) ignores case and punctuation, skips up to two leading
  filler words ("Hey", "OK"), and lets a word of five or more letters differ
  by one edit, so transcription variants such as "Wiggle." for "Wiggles," count.
- **Ambient requests run only on a person's confirm** (security fix,
  2026-12-10, revised 2026-12-12). Always-on input is ambient
  ([Voice Apps → Ambient and explicit input](Voice-Apps.md#ambient-and-explicit-input)):
  anyone near the microphone, a recording or a television can say the name.
  The ambient commit gate of `ah-voice` (`ah_voice::ambient_commit`) creates
  a task from an ambient request only when its own confirm surface attests
  the confirming input as a person's (`InputOrigin::Person`)
  ([Voice Read-Back → Ambient input](Voice-Read-Back.md#ambient-input) has the
  threat model: agents on the same desktop, Agent Harbor's own desktop
  automation among them, are adversaries).
  - The listener transcribes (`--print-voice-prompt`), strips the name, and
    reads the request back on this device, in the launcher's confirm view. A
    notification read-back (Cancel, Edit and Run task, from an allowlisted
    server on a Wayland session) exists, but its allowlist ships empty until
    the nixosTest `ah-voice-read-back-desktop-test` has run under the VM
    isolation unit and gated an entry, so no server gets it today. It keeps
    none of the audio and puts nothing into the composer by itself.
  - The confirm view is a section above the composer with the request text
    and Cancel and Run task. Run task takes only a pointer press that begins
    at least 1 s after the view appeared and after its last change (a new
    read-back, a note, a layout change, the button or the window moving, the
    window resizing or gaining or losing focus, the launcher showing again
    after it was hidden, or starting to hide); every such change re-arms
    it. The buttons take no keyboard focus and have no default accessibility
    action (an accessibility press is no input event and is never attested).
    While the view shows, the composer neither changes nor sends.
  - The view is offered only where its window is a native Wayland client: on
    X11 (Xwayland included), macOS and Windows the toolkit does not report
    whether a click was injected, so a click there cannot count as a
    person's, and the request is refused with "use hold-to-talk or the
    launcher". Windows also has no clock that counts sleep for the
    read-back's deadline.
  - A click that does not confirm (one the platform cannot attribute to a
    person, or any click pressed or released while an `ah desktop` session
    is registered, whatever its metadata says) leaves the read-back pending
    and on screen with a note saying why; the person's own click can still
    confirm it until the deadline.
  - "Edit" (notification only) places the request into an empty composer,
    never appended to a draft, and neither shows nor focuses the launcher.
  - A request holding a format character (Unicode general category Cf:
    bidirectional controls, zero-width characters, joiners, the byte-order
    mark, tags) or another default-ignorable code point, a control character
    other than whitespace, a character of a right-to-left or explicit
    bidirectional class (R, AL, AN, embeddings, overrides, isolates), or more
    than two combining marks in a row is refused, not cleaned; so is one
    wider than 100 display columns (a CJK character counts two). Runs of
    whitespace become one space.
  - The confirmed request runs as `ah task create --prompt=<read-back text>`,
    exactly the text shown, and a notice "Starting this task" repeats it.
  - `ah task create` refuses `--voice-required-leader` without
    `--print-voice-prompt`, so no CLI invocation turns ambient speech into a
    task by itself, whoever runs it.
  - Hold-to-talk and the launcher, explicit acts at the device, run
    requests as before.

  The real-session checks this still needs are listed in
  `issues/2026-12-10-ambient-voice-requests-need-a-confirm-surface-a-person-can-prove.org`.
  _Proposed, 2026-12-10 (security fix); awaiting operator approval. The
  read-back was already required by the bullet above; the implementation
  skipped it and created a task from any ambient utterance that opened with
  the name._

- The normal resident Tier-1 memory budget applies with always-on disabled.
  Always-on mode must report its additional RSS, idle CPU, thread, and audio
  device costs separately and must not load ASR/TTS or large semantic-index
  models into the baseline resident launcher. The keyword spotter's share of
  the always-on budget is about 6 MB resident and about 1.7% of one core while
  listening, as the prototype measured
  (`PoC/voice-mode/wake-and-voice-id/README.md`).
- When the user has enrolled their voice, an accepted wake is also checked
  against the enrolled voice profile; a rejected wake shows a subtle
  "heard, not acting" cue in the tray and sends nothing.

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

### Incoming Calls

The launcher shows incoming call requests and urgent calls
([Voice Channel](Voice-Channel.md#urgent-calls)) as an overlay: an urgent call
rings with its reason and "Why now" and offers Answer, Decline, Later and Text
me instead; nothing is captured until Answer (approved 2026-11-21 by Zahary
Karadjov).

## Shared Launcher Shell

The window is a compact composer, not a dashboard. Its layout follows the
convergent design of current LLM chat and agent composers: one prompt box,
a slim toolbar, and everything else on demand.

- The window is 640 logical pixels wide, without a title bar, with rounded corners. Its
  height follows the content: an empty composer is about 110 px tall, and it
  grows with the prompt (which scrolls after about 200 px), autocomplete
  results, mention chips, status, and open panels.
- From top to bottom: the prompt; autocomplete results while a sigil token is
  being typed; chips for the mentions the launcher understood; an
  active-capture row while audio or screen capture is live; one status row
  for errors, notices, and progress; the toolbar; the open panel.
- The toolbar holds the Task/Chat switch, chips that show the current
  context and open a picker, an options button, a hold-to-talk microphone
  button, and the send button. In Task mode the chips are the workspace whose
  manager receives the prompt and the manager's model; in Chat mode they are
  the selected services and the browser profile.
- The window can be moved by dragging any empty part of it, as in Spotlight.
  It opens centered near the top of the monitor the first time and keeps the
  user's position on later shows while the process is resident.
- Long-tail settings live in panels that open below the toolbar inside the
  window: the options panel (repository, branch, default agents, execution,
  working copy, delivery, timeout, recording, and sandbox switches), and
  pickers drilled into from it. Lists are never permanently expanded.
- Controls that the underlying command path does not support are hidden or
  shown disabled with a short reason, rather than explained in banners.
- The shell dismisses on Esc, focus loss where platform-appropriate, or repeated
  hotkey activation, while preserving draft text as long as the process remains
  resident. A successful launch clears the draft.
- The shell must not include dashboard monitoring chrome, marketing content,
  hero typography, or nested card layouts.

## Shared Prompt Input Behavior

Both modes use one prompt input component and one prompt view-model contract:

- Multi-line text area with placeholder text, selection, paste, undo/redo,
  long-prompt scrolling, and predictable focus.
- `Shift+Enter` inserts a newline. `Enter` accepts the highlighted
  autocomplete row when one is shown, and otherwise submits.
- Empty prompts, whitespace-only prompts, too-long prompts, unavailable launch
  targets, daemon failures, and adapter failures render explicit validation
  states and do not silently dismiss the window. Failures that may succeed
  unchanged (daemon and launch failures) offer Retry; validation failures do
  not.
- Draft text survives mode switching and launcher hide/show while the process is
  resident.
- Loading and disabled states are visually intentional and keyboard reachable.

## Prompt Sigils

Launch options can be chosen without leaving the prompt. Sigil tokens open an
autocomplete list inline in the composer, and a token the launcher understands
is shown as a chip under the prompt. The prompt stays plain text, as on the TUI
and WebUI task-entry surfaces; chips are a reading of the text, not separate
state, so editing or deleting the token changes the chip.

| Mode | Sigil | Completes                                               | Inserted text                              | Effect                                                                                                       |
| ---- | ----- | ------------------------------------------------------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| Task | `@`   | Agents, repositories in the workspace, repository files | `@codex`, `@agent-harbor`, `@path/to/file` | Agents and repository override the toolbar and options for this task; files stay in the prompt as references |
| Task | `/`   | Workflows                                               | `/test-rust`                               | Stays in the prompt; expanded by the workflow system                                                         |
| Chat | `@`   | Web chat services                                       | `@claude`                                  | Overrides the selected services for this message                                                             |
| Chat | `/`   | Capabilities: `/research`, `/think`, `/stream`          | `/research`                                | Turns the capability on for this message                                                                     |

- One `@` covers agents, repositories, and files, because existing surfaces
  already use `@` for files. Agents and repositories rank above files: there
  are few of them, so `@c` reaches an agent before a file path. A token
  resolves to an agent or repository only when it exactly matches one of its
  names (`@claude`, `@claude-code`, `@agent-harbor`); anything else is a file
  reference.
- The same text means different things per mode: `@claude` is the Claude Code
  agent in Task mode and the Claude service in Chat mode. Switching modes
  re-reads the prompt.
- `@agent*N` runs N copies of an agent (1 to 9). In the autocomplete list,
  Left/Right change the count of the highlighted agent before it is inserted.
- Agent, repository, service, and capability tokens are launch options, so they
  are removed from the text sent to agents or services. File and workflow
  tokens are kept.
- Tab or Enter accepts the highlighted row and adds a space after it, so the
  next word can follow immediately. Up/Down move the highlight and Esc closes
  the list. A token that already names a completion closes the list, so Enter
  submits.
- The services chip in Chat mode shows the effective services; when they come
  from prompt mentions, its text uses the accent color. In Task mode the
  effective agents are visible as mention chips and in the options panel.
- The chip's remove button deletes the token from the prompt.

Besides these sigils, the launcher offers Agent Harbor's
[input commands](Input-Commands.md), such as `/search` (`/s`) and
`/search-chats` (`/sc`), whose results replace the autocomplete list as the
user types (FES-AREQ1). How they share `/` with workflows is open decision D1
of that spec.

These sigils are specific to the launcher. The TUI uses `/` for filesystem
paths (see [Task-Entry-TUI-PRD.md](Task-Entry-TUI-PRD.md)); aligning `/` across
surfaces is tracked separately.

## Coding Task Mode

Coding task mode launches Agent Harbor coding tasks through the Tier-2 daemon.
It inherits task creation semantics from the WebUI and TUI task-entry specs while
optimizing for quick launch from the user's current context.

### Required Selectors

These choices must be reachable from the keyboard. They live in the toolbar,
the options panel, or prompt sigils, not in permanently expanded lists.

- **Agents**: toolbar chip and agents picker (default selection with counts),
  or `@agent` / `@agent*N` mentions for one task. Rows show provider and the
  `@` alias; unavailable agents are disabled.
- **Repository and branch**: options panel pickers, or an `@repository`
  mention. A mentioned repository launches from its first branch unless it is
  the selected repository.
- **Workflows**: `/workflow` autocomplete.
- **File/context references**: `@file` autocomplete; references stay in the
  prompt.
- **Advanced launch options**: execution strategy, working copy, delivery,
  timeout, recording, web search, network, and containers in the options
  panel, as they become available in M12f and the underlying daemon RPC.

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
- The launcher dismisses after the launch result, not before it, so a failure
  can offer Retry (operator, 2026-11-18; amends the earlier "about 50 ms
  dismiss" wording in Auto-Daemonization.md).
- Every task the launcher submits declares `origin: launcher`. The control-socket
  RPC carries an `origin` field and the daemon records it (operator, 2026-11-18).
- Quick-launch mode: the resident-mode key `background.quick-launch-shortcuts`
  is read at startup; off means no global shortcuts are registered. The
  launcher stays reachable with `ah server show-launcher`, which is also the
  GNOME-Wayland keybinding fallback (operator, 2026-11-18).

## Web Chat Mode

Web chat mode starts browser-backed AI chat prompts using the ask-expert /
chat-adapter infrastructure. It is optimized for fanout: the user should see
which services and accounts will receive the prompt before submission.

### Required Selectors

These live in the toolbar (services and profile chips), the services panel
(services plus capability switches), the chat options panel (profile,
timeout, result handling), or `@service` and `/capability` sigils.

- **Service multi-selector**: supports selecting one or more services. The
  initial service set must reflect what the implementation exposes, with the
  current documented baseline of ChatGPT, Claude, Gemini, and Grok from
  [Ask-Expert-Command.md](../docs/Ask-Expert-Command.md). Additional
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

- The launcher submits web chat through the daemon's REST API. The daemon gets
  a chat-submit endpoint if it has none; chat adapters are never linked into the
  resident process (operator, 2026-11-18).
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

- Neutral surfaces with a single accent color. The accent marks focus, the
  highlighted row, understood mentions, and enabled switches. Red is reserved
  for errors and amber for warnings and sign-in needs; no other status colors.
- On macOS the card is translucent over a window-server blur of what is
  behind it, like Spotlight. Other platforms draw it opaque until their blur
  is wired (Windows acrylic, KDE blur).
- Dark and light themes that follow the system appearance;
  `AH_BACKGROUND_THEME=dark|light` pins one.
- Compact density suitable for a launcher; near-invisible borders and
  separators.
- Stable typography hierarchy across both modes; the system UI font.
- No nested cards and no decorative gradients/orbs.
- Token-driven colors, spacing, radii, and type decisions adapted to Slint.

## Keyboard and Accessibility Requirements

- Opening either shortcut focuses the prompt.
- Tab/Shift+Tab move through toolbar controls in a stable order.
- `Cmd+,` (`Ctrl+,` elsewhere) opens the options panel. In a panel, Up/Down
  move, Enter/Space activate, Left/Right adjust steppers, counts and switches,
  and Right opens a nested picker. Backspace goes back from a picker.
- Esc closes autocomplete first, then a nested picker, then the panel, then
  dismisses the launcher.
- All controls have accessible names and state descriptions in the Slint
  accessibility tree where the platform backend supports them.
- Focus rings must be visible in keyboard navigation and subdued for pointer
  interaction, consistent with the WebUI design system.
- Platform hotkey diagnostics must explain registration failures, conflicts, and
  permission problems without crashing the launcher.
- A global shortcut that cannot be registered degrades; it never ends the
  process. The tray is installed anyway, the failed shortcut is marked disabled
  in the menu with the reason, a diagnostic is written, and the other shortcuts
  keep working (operator, 2026-11-18).

## Configuration and Defaults

- Direct mode shortcuts are configurable.
- Hold-to-talk shortcut, always-on enabled/disabled state, leader token (the
  Manager's name, with no configuration default), leader suffix (empty by
  default), silence timeout, max capture duration, microphone device, and
  audio-save policy are configurable. Microphone selection uses explicit
  `default`, `id:<device-id>`, or `name:<device-name>` forms.
- Last-used coding selections and web chat selections are remembered separately.
  They are launcher-only keys in the local database, for both modes, seeded once
  from the TUI's keys when the launcher has none (operator, 2026-11-18).
- Defaults can come from repo context, Agent Harbor config, browser-profile
  config, or daemon state, but the UI must show the selected effective value.
- Config paths and writes must respect the user's Nix-managed environment:
  source-controlled dotfiles are edited through their source repo, not by
  writing directly into read-only symlinks under `~/.config`.

### Decisions of 2026-11-18

The operator decided the following on the tray audit
(`milestones/2026-11-18-Slint-Tray-and-Launcher.milestones.org`):

- Tier 1 is relaunched after a crash on every platform, throttled like the
  daemon's unit.
- A restart announces only feedback requests it has not announced before
  (announced request ids are remembered).
- The residency budget is measured on a release build with the launcher hidden,
  the tray installed, the feeds running and always-on voice off, after a settle
  period: 50 MiB on macOS and Linux, 120 MiB on Windows. Always-on voice is a
  separate delta. If the build is over, report it and the operator chooses.
- Windows is in scope: Tier 1 launch submission over a named-pipe control
  channel, and tray parity.
- Global input has one owner. The Electron app's tray and global shortcuts are
  retired; its shortcuts become in-app and non-global.

### Not Yet Wired

The composer shows these controls in their final place; the backing behavior
is still missing and is marked with `TODO` comments in `crates/ah-background`:

- **Workspace picker** lists only the workspace the launcher started in.
  Enumerating workspaces and routing task prompts to the chosen workspace's
  manager depends on [Workspaces.md](Workspaces.md) and
  [Manager-Agent.md](Manager-Agent.md).
- **Manager model** is selectable but not sent with the launch: the
  `[manager]` section of [Configuration.md](Configuration.md) has no model key,
  and the list of models should come from the manager harness.
- **Error details** button: the detail view behind the concise status message
  is not specified yet.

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
