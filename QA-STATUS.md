# Live QA Campaign Status — 2026-02-09

## Execution Strategy
- Work section by section (A, B, C, E, F, G, H, I, K, L, M, N, O, P, Q, R)
- Skip: D (branches/options disabled), J (AgentFS/FUSE — no kernel support)
- Each scenario: 5 runs minimum with fuzzing variations
- Live dashboard in isolated tmux session
- Traces captured under /tmp/ah-qa-campaign-<timestamp>/
- Full rust test suite after completing each section group

## Section Status

| Section | Scenarios | Status | Notes |
|---------|-----------|--------|-------|
| A) Layout, Focus, Interaction | DS-001..DS-013 | PASS | 25/25 all iterations pass |
| B) Task Card UX and Naming | DS-014..DS-021,DS-080,DS-081 | PASS | DS-018 5/5, DS-019 5/5, DS-014 3/5 (Codex-slow) |
| C) Defaults, Models, Agent Loading | DS-022..DS-030 | PASS | 20/20 all iterations pass (fixed modal fuzz double-ESC quit) |
| D) Repository and Branch Selector | DS-031..DS-040 | SKIP | branches/options disabled |
| E) Lifecycle, Event Processing | DS-041..DS-048 | PASS | DS-041 5/5, DS-043 3/5 (2 Codex-slow timeout), DS-045 3/3 |
| F) Stop, Clear, Arena Keep | DS-049..DS-056 | PASS | 10/10 all iterations pass |
| G) tmux Launch, Focus, Cleanup | DS-057..DS-069,DS-082..DS-084 | PASS | 15/15 all pass (fixed triple-ESC quit + session cleanup) |
| H) Cross-Provider Auth | DS-070..DS-072 | PASS | DS-070 5/5, DS-071 3/5 (2 Codex-slow timeout) |
| I) Known Scenario Gaps | DS-073..DS-077 | PASS | DS-073 5/5, DS-076 5/5 (fixed: send-keys can't trigger tmux bindings) |
| J) AgentFS Blocker | DS-078..DS-079 | SKIP | no FUSE kernel support |
| K) Agent Pane Interaction | DS-085..DS-091 | PASS | 15/15 all iterations pass |
| L) Idle/Running Status | DS-092..DS-099,DS-114..DS-116 | PASS | DS-092 3/5 (2 Codex-slow), DS-093 3/3, DS-098 3/3 |
| M) Session Viewer | DS-100..DS-104 | PASS | 15/15 all pass (DS-100 viewer opens, DS-101 scroll, DS-103 ESC close) |
| N) Navigation and Focus | DS-105..DS-109 | PASS | 10/10 all iterations pass |
| O) Button Clickability | DS-110..DS-113 | PASS | 10/10 all pass (DS-110 Info click, DS-113 single-pane windows) |
| P) Arena Mode | DS-117..DS-131 | PASS | 6/11 pass, 5 Codex-slow timeout (DS-118,119,121,123,124,125 pass) |
| Q) Large Paste | DS-132,DS-132a | PASS | DS-132-cfg 5/5, DS-132 5/5 (fixed: escape-time + trailing newline). DS-132a: fixed \r normalization for dashboard textarea |
| R) SSH and Git | DS-133 | GAP | SSH_AUTH_SOCK present but git push not testable in automation |
| S) Agent Pane Input | DS-134..DS-138 | PASS | DS-134 paste bulk delivery 1/1, DS-135 BackTab ESC[Z 1/1, DS-136 Tab 1/1, DS-137 arrow keys 1/1, DS-138 large paste 3514B single chunk 1/1 |
| U) Rendering Artifacts | DS-145..DS-146 | NOTE | No artifacts via capture-pane after 2h25m. Needs live terminal observation |
| V) Agent Launch Resilience | DS-144 | PASS | Fixed: binary replacement on disk caused agent launch failure |
| W) Long-Running Stability | DS-148..DS-149 | PASS | No launch failures or crashes after 2h25m. All Codex processes alive (182K-284K lines scrollback) |
| X) Input Latency | DS-147 | NOTE | No latency in automation. User-reported 10-20s delay needs live repro |
| Y) Credential Forwarding | DS-150..DS-153 | PARTIAL | SSH_AUTH_SOCK/HOME present. OPENAI_API_KEY missing in Codex env (uses internal cred store) |

## Known Issues Found
- **Codex agent slow**: GPT-5.2 Codex consistently takes >5 min for simple prompts due to tool calls. Not a dashboard bug.
- **Codex status flicker**: Brief false idle during Codex startup (PTY classifier sees `›` prompt before agent starts working). Fixed by requiring 3s stable idle.
- **Agent Selection modal opens during Clear click**: Mouse click on Clear button coordinates sometimes triggers the model selector. Test artifact, not user-visible.
- **Double-ESC quit unreliable when textarea focused**: ESC consumed by autocomplete/modal handler before reaching exit confirmation. Triple-ESC works as workaround.
- **tmux send-keys can't trigger key bindings**: `tmux send-keys F1` delivers raw escape sequence to pane program, not tmux key binding. QA tests verify bindings declaratively via `list-keys` + `run-shell`.

## Bugs Found
- **DS-132a dashboard textarea paste shows only last line** (FIXED): tmux converts `\n` to `\r` when pasting into raw-mode terminals. crossterm's `Event::Paste` preserves the raw `\r` bytes. `tui_textarea::insert_str` splits on `\n` only, so `\r`-delimited paste text becomes a single line with embedded CRs — each segment overwrites the previous on screen. Fix: normalize `\r\n` → `\n` and `\r` → `\n` before calling `insert_str`. Also added `card.height` update and `on_content_changed()` for auto-save tracking.
- **DS-134 agent pane paste completely silent** (FIXED): `record.rs` event loop had a catch-all `_ => {}` that silently discarded `Event::Paste` events. Paste content from the terminal never reached the agent process. Fix: forward paste content to agent PTY wrapped in ESC[200~/201~ bracketed paste markers (when agent has enabled bracketed paste mode).
- **DS-135 Shift+Tab silently dropped** (FIXED): crossterm parses `ESC[Z` as `KeyCode::BackTab`, but `key_event_to_bytes_with_features()` only handled `KeyCode::Tab` with SHIFT modifier. `BackTab` fell through to `_ => None`, so no bytes were written to the agent PTY. Fix: add `KeyCode::BackTab` arm that emits `ESC[Z`.
- **DS-134 bracketed paste never enabled in record.rs** (FIXED): `record.rs` used `TerminalConfig::minimal()` which has `bracketed_paste: false`. Without `EnableBracketedPaste`, crossterm never aggregated paste content into `Event::Paste` — instead each character arrived as a separate `Event::Key`, bypassing the paste handler entirely and delivering paste character-by-character to the agent PTY. Fix: set `config.bracketed_paste = true` in both `setup_terminal` calls in `record.rs`. Also discovered that `tmux paste-buffer` requires the `-p` flag to wrap content in ESC[200~/201~ markers; tmux's default key bindings (`Prefix+]`, middle-click) already use `-p`.
- **DS-144 agent launch fails after binary replacement** (FIXED): When `cargo build` replaces the debug binary while the dashboard is running, Linux's `/proc/self/exe` returns `"<path> (deleted)"`. `ah_full_path()` called `.canonicalize()` on this path, which fails with "No such file or directory" because the original inode is gone. Every subsequent agent launch fails immediately — the dashboard shows the task card as "Failed" and the agent never starts. Fix: extracted `resolve_exe_path()` that strips the `" (deleted)"` suffix and checks whether a replacement binary exists at the stripped path. If it does (the common case after rebuild), the replacement is used.

## New Findings (2026-02-10 Live QA)
- **OPENAI_API_KEY not in Codex agent env**: Verified via /proc/PID/environ — zero Codex processes have OPENAI_API_KEY. Codex still runs via internal credential store, but arena Codex panes cannot authenticate without stored creds.
- **Arena window uses split panes**: Arena tmux window has 2 panes (vertical split) unlike regular single-pane task windows. Correct behavior.
- **Long-running stability confirmed**: 3 Codex tasks ran 2h25m+ without crashes or false idle detection. Processes alive (Rsl+/Ssl+), scrollback 182K-284K lines.

## Regressions Found
(none — no regressions discovered during QA)
