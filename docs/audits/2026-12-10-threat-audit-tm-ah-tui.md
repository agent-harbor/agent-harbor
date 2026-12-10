# Threat-model audit: tm-ah-tui (TUI and terminal handling), 2026-12-10

<!-- cspell:ignore neutralised stringn -->

Session `tm-ah-tui` (a resumed session; the first one stopped at its
account's usage limit and left no notes). Audited at `agents` =
`f358c1fb7f2eacdcefe217371d0477e7b2d7a68a` (cited `@f358c1fb7f`). Before
filing, `issues/` was re-checked at the mirror's newer tip `77556e7c1e`: no
issue there covers these findings.

Method: light mode. Code reading with `rg`, `git show` and `git grep` at the
tip, and the pinned dependency sources in the local cargo registry. Nothing was
built, run or tested. Two reviewers read the surfaces, and two more independently
re-read every candidate before it was filed. Each finding was
de-duplicated against `issues/` and audit-mgr's claim ledger
(`audit-claim check`) and claimed (`audit-claim add` / `update`). No spec or
code was edited.

## Surfaces read

- `crates/ah-tui/src`: `terminal.rs`, `notification_inject.rs`, `viewer.rs`,
  `view/session_viewer.rs`, `view_model/session_viewer_model.rs`,
  `inline_prompt.rs`, `replay.rs`, `view/activity_card.rs`,
  `view_model/share_modal.rs`, `click_to_open.rs`, `switchable.rs` (link
  open), `agent_session_loop.rs` (external editor dispatch),
  `view/agent_session_view.rs`, `view/dashboard_view.rs`,
  `view/status_bar.rs`, `view/inbox_popup.rs`, `view/text_utils.rs`,
  `model_names.rs`, `passthrough_control_bridge.rs`, and the passthrough,
  headless-mirror, follower-socket and inject paths of `record.rs`.
- `crates/ah-recorder/src`: `terminal_state.rs`, `passthrough_recorder.rs`,
  `screen_snapshot.rs`, `link_resolver.rs`, `ipc.rs` (socket modes).
- `crates/ah-mux/src`: `screen.rs`, and the send-text, title and naming paths
  of `tmux.rs`, `wezterm.rs`, `tilix.rs`, `utils.rs`. `crates/ah-mux-ah`
  (titles).
- `crates/ah-tui-multiplexer/src`: `session_launcher.rs`,
  `attach_placement.rs`, `view_placement.rs`.
- `crates/ah-cli/src`: `session_attach_terminal.rs`, `show_execution.rs`,
  `predictive_echo.rs`, `session_attach_placement.rs`, `viewer_upgrade.rs`,
  `session_report.rs` (`inert_text`), `daemon/agent_screen_collector.rs`.
- Read at the tip without checkout: `crates/ah-core/src/recorder_control.rs`
  (`authorize_steering`), `crates/ah-rest-server/src/{executor.rs,
session_delivery.rs, task_socket.rs, terminal_snapshot.rs,
handlers/sessions.rs}`, `crates/ah-domain-types` (`paste_safe`,
  `inert_mentions`, `render_harness_elements`), `crates/ah-llm-usage`,
  `crates/ah-plugin-protocol/src/sanitize.rs`.
- Dependencies: ratatui 0.29.0 (`Span`, `Paragraph`, `Buffer::set_stringn`,
  crossterm backend), unicode-width 0.2.0, vte 0.15.0, vt100 fork checkouts
  `2a2fc6a` and `bdca3e6` (the pinned `7f8e9d6` is not cached locally).
- SWEEP: `rg 'x1b\]|OSC|osc52|OSC 8|hyperlink|bracketed|paste|clipboard|set_title|SetTitle|notify'`
  over `crates/ah-tui`, `crates/ah-mux*` and `crates/ah-recorder`; every hit
  read.

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: all sections. It has **no terminal
  surface**: no asset, trust boundary or invariant covers the bytes sessions
  send to the operator's terminal, the replies that terminal sends back, text
  typed into an agent's terminal by Agent Harbor, or strings handed to a
  multiplexer. Its only terminal-adjacent rule is the loopback callback's
  "must not reflect untrusted query values ... into terminal output". Every
  finding below is therefore also a missing attack path (class b).
- `specs/Agent-Notification-Channel.md`: ANC-AREQ7 (§ 2, ~270-324),
  § "The note's text" (~3015-3060), § TUI injection (~3340-3570), § Security.
- `specs/Session-Lifecycle.md` § Unified Delivery (~107-222).
- `specs/CLI/session.md` (`ah session attach`, the session report's inert
  text rule at 769-772, `--answer/--text` draft at 2925),
  `specs/CLI/tui.md`, `specs/Agent-Activity-TUI-PRD.md` (share, inbox),
  `specs/Notification-Routing.md` (title/body handling),
  `specs/SC8-In-VM-Recording.md`, `specs/ah-agent-record.md` (passthrough,
  replay), `specs/3rd-Party-Agents/*-Recording-Notes.md`,
  `specs/Process-Memory-Bounds.md` (PMB-AREQ1, OSC payload bound),
  `specs/Terminal-Multiplexers/GNU-Screen.md`.

## Findings (filed, all provisional, `class: security`; all reported to audit-mgr)

| #   | Severity | Actor           | Issue                                                                                                                                                                                                                                                                                                                 |
| --- | -------- | --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | —        | —               | a security record held until its fix lands                                                                                                                                                                                                                                                                            |
| 2   | —        | —               | a security record held until its fix lands                                                                                                                                                                                                                                                                            |
| 3   | —        | —               | a security record held until its fix lands                                                                                                                                                                                                                                                                            |
| 4   | —        | —               | The terminal recorder's parser: HELD, fix pending <!-- 4b: neutralised -->                                                                                                                                                                                                                                            |
| 5   | —        | —               | The GNU screen multiplexer backend: HELD, fix pending <!-- 4b: neutralised -->                                                                                                                                                                                                                                        |
| 6   | medium   | sandboxed agent | [ah-tui draws agent-supplied text with ratatui paragraphs that keep control characters, so the text reaches the terminal as escape sequences](../../issues/2026-12-10-ah-tui-draws-agent-supplied-text-with-ratatui-paragraphs-that-keep-control-characters-so-the-text-reaches-the-terminal-as-escape-sequences.org) |

Live or latent:

- 1, 2 and 3: each is a security record held until its fix lands.
- 4 and 5: HELD, fix pending. <!-- 4b: neutralised -->
- 6 is live through the status bar's `model` widget, and behind one key
  through the dashboard log.

Classes:

- (a) claimed but not implemented: 4 (PMB-AREQ1).
- (b) missing attack path: 4, 5 and 6; the threat model names no terminal or
  multiplexer boundary.
- (c) code defects: injection (5, 6), DoS through unbounded allocation (4).

## Deferred (ranked; not filed)

1. **Delivered prompts keep `@path` live for non-operator senders (low).**
   `prompt_paste_text` applies `paste_safe` but not `inert_mentions`
   (`crates/ah-tui/src/notification_inject.rs:1139-1145@f358c1fb7f`, pinned by
   its test at ~2885). The spec decides this on the premise that the prompt
   "is the operator's own text" (`specs/Agent-Notification-Channel.md:3558-3562`),
   but ANC-AREQ7 (`:291-296`) types peer-agent messages through the same
   path, so a peer's message keeps the file mentions that `inert_mentions`
   exists to neutralize (`:3502-3505`). <!-- 4b: neutralised --> This is a
   spec contradiction to resolve first.
   Confirmed by a second reader. Not filed because of the six-issue cap.
2. **Free-form question answers are typed raw (low, latent).** The Manager's
   answer text reaches `Keystroke::Type(text)` then Enter with no control
   character filter (`crates/ah-scenario-format/src/agent_question/tui.rs:427-430,204`;
   `crates/ah-tui/src/record.rs:8873-8886`). The "no control characters,
   bracketed paste" rule (`specs/CLI/session.md:2925`) sits in a Draft
   section, so this is a gap rather than a violation. Confirmed by a second
   reader; impact stays inside the worker's sandbox; Manager auto-answer is
   opt-in.
3. Noted inside a security record held until its fix lands; not filed
   apart. <!-- 4b: neutralised -->
4. **`ah agent replay --llm-traffic` prints captured bodies and headers raw
   (low).** `crates/ah-recorder/src/llm_traffic.rs:163-233`. Capture is opt-in
   and the command is explicit.
5. **`strip_problematic_sequences` keeps C1 controls (low, unconfirmed).**
   The function behind `sanitize_display_text`
   (`crates/ah-tui/src/view/text_utils.rs:130-217`) drops only ASCII
   controls, so C1 controls survive. <!-- 4b: neutralised -->
   `sanitize_terminal_text` in `ah-plugin-protocol` drops them. This matters only on terminals that
   act on C1 controls arriving as UTF-8.
6. **Click-to-open passes a workspace file name as a bare editor argument
   (unconfirmed).** Whether a file name can be read by the editor as
   something other than a file name was not checked
   (`crates/ah-tui/src/click_to_open.rs`). <!-- 4b: neutralised --> The argv
   is shell-quoted, so there is no shell injection.
7. **TUI-injection decision is first-come when none is sent (informational;
   rejected as a defect).** The code is `notification_inject.rs:1248-1318`.
   `ah agent start` sends its decision before spawning the agent
   (`crates/ah-cli/src/agent/start.rs:1194-1196`). The gap is only when no
   decision is sent, and arming buys the agent nothing beyond what the spec
   accepts for agent-sent turn boundaries.
8. **The share modal copies the server's permalink to the clipboard as
   returned (informational).** No check confirms it is under the configured
   origin (`crates/ah-tui/src/view_model/share_modal.rs:489-498`). The server
   is trusted for this.

Candidates refuted:

- **Unbounded OSC buffer in vte 0.15 `std`.** The pinned vt100 fork `7f8e9d6`
  descends from the 64 KiB OSC payload limit
  (`specs/Process-Memory-Bounds.md:152-183`). <!-- 4b: neutralised -->
- **Agent Activity cards.** The per-character content renderer overwrites
  zero-width controls (`agent_session_view.rs:284-345`).
- **Session viewer, `--fast` replay and share-link joins.** All redraw from
  the vt100 model, whose cells never hold controls.
- **Session and IPC sockets.** They are owner-only (0600 in a 0700
  directory), and steering through the follower socket requires a
  kernel-attested unsandboxed peer (`authorize_steering`).
- **Notification TUI injection.** `paste_safe`, `inert_mentions`, element
  escaping, the 64 KiB IPC cap and one decision per recording all hold as
  specified.
- **Click-to-open under tmux and other backends.** The argv is shell-quoted
  (`external_editor_command_line`).
- **`agent_screen_collector.rs`.** It runs its own agent in a private home
  and types only constant keys; it captures no other pane or user.

Already claimed elsewhere, not refiled: two `ah-mux` findings claimed by the
`ah-tmux` audit. <!-- 4b: neutralised --> Also already routed: issues
113, 114 and 123.

## What could not be checked

- **No terminal or multiplexer was run.** <!-- 4b: neutralised -->
- **The pinned vt100 `7f8e9d6` source** is not in the local cache. Its OSC
  bound is taken from the spec and the commit history of `Cargo.lock`.
- **The passthrough recorder's own follower socket.** How it authorizes
  steering, and whether a sandboxed process can reach it (in-VM recorder,
  ACP terminal executor), was not determined. <!-- 4b: neutralised -->
- **Multi-tenant hubs.** Whether a hosted deployment runs one daemon or
  executor hub for several tenants' sessions was not verified.
- **Share-link joins.** Whether the share-join stream carries `LlmUsage`
  events (and so issue 6's model widget) was not verified.
